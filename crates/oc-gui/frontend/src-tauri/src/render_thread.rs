//! Background streaming render thread.
//!
//! Architecture:
//!   Main thread → [Command channel] → Render thread → [Ring buffer] → Audio callback
//!
//! The render thread synthesizes audio in chunks (CHUNK_FRAMES) ahead of the playhead.
//! It keeps independent instrument sources and effect chains alive during playback,
//! only recreating them when the project structure changes.
//!
//! The audio callback is completely lock-free: it reads from the ring buffer
//! and outputs silence on underrun.

use std::borrow::Cow;
use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use oc_audio::click::{ClickEvent, ClickSettings, ClickTrack, CountInPlan};
use oc_audio::{AudioProcessContext, AudioProcessInput};
use oc_dsl::ast::{Effect, InstrumentPath, ParamValue, PresetDef, Project};
use oc_dsl::timing::ProjectClock;
use oc_engine::block_source::{BlockSource, SmartSource, SourceOutput};
use oc_engine::clip_lane::ClipLanes;
use oc_engine::control_link::MidiControlInput;
use oc_engine::graph::{
    AudioGraph, GraphLiveInputs, PreparedGraphBlock, PresetMacroInput, StereoDelayCompensator,
};

mod clip_gain_reload;
mod clip_prime;
mod deferred_lanes;
mod device_progress;
mod lane_build;
mod loop_chase;
mod rack_macro;
mod seek_history;
mod source_reuse;
mod track_preview;
use oc_engine::interpret::{self, InterpretSettings, MidiEvent, MidiMessage};
use oc_engine::media_cache::MediaKey;
use oc_engine::soundfont::SoundFontScoreScope;
use oc_host::PluginTransport;
pub(crate) use rack_macro::RackMacroEdit;

use crate::first_block::{FirstBlock, StartPath};
use crate::meters::{Correlation, GONIOMETER_VALUES, MeterHub, MonitorValues, goniometer};

/// How many frames to render per steady-state chunk. ~93ms at 44100Hz.
/// Large enough to amortize per-chunk overhead, small enough for responsive seek.
pub const CHUNK_FRAMES: usize = 4096;

/// The first chunk of a playback generation is short so sound starts sooner.
pub const FIRST_CHUNK_FRAMES: usize = 1024;

/// Frames of the next chunk after `rendered` frames of this playback
/// generation.
///
/// The opening chunk is short so sound starts sooner, but the device plays it
/// out in a few milliseconds; a full chunk right behind it would still be
/// rendering when it ran out. Each later chunk is therefore at most twice the
/// audio rendered before it, which keeps a chunk renderable before the queue
/// ahead of it plays out while the render runs at least twice as fast as real
/// time. Sizes double from the opening chunk to [`CHUNK_FRAMES`] in powers of
/// two that end where the first full chunk would, so the ramp changes only
/// where the first few chunks end, and every generation splits the timeline
/// the same way whatever the device has consumed.
pub const fn next_chunk_frames(rendered: usize) -> usize {
    let mut frames = FIRST_CHUNK_FRAMES;
    if rendered < FIRST_CHUNK_FRAMES {
        return frames;
    }
    if rendered >= FIRST_CHUNK_FRAMES + CHUNK_FRAMES {
        return CHUNK_FRAMES;
    }
    let to_grid = FIRST_CHUNK_FRAMES + CHUNK_FRAMES - rendered;
    while frames < CHUNK_FRAMES && frames <= rendered && to_grid.is_multiple_of(frames * 2) {
        frames *= 2;
    }
    frames
}

/// Smallest ring buffer capacity in frames, ~2 s at 44.1 kHz. The ring is
/// capacity, not a fill target: the lookahead bounds how much of it is used.
const RING_BUFFER_FRAMES: usize = 88200;

/// Audio the producer keeps queued ahead of the device, in milliseconds.
///
/// A chunk's render time is set by its longest chain of dependent plugins, so
/// one plugin that stalls, or a dense passage, can hold a chunk past its own
/// duration; the queue plays on meanwhile. Half a second rides out a stall
/// several chunks long. A mixer edit is heard after the queued audio, so this
/// is also the bound on how late an edit sounds.
const LOOKAHEAD_MS: usize = 500;

/// Fewest frames the lookahead holds at any rate: the opening chunk and two
/// steady chunks, so a low rate still queues whole chunks.
const MIN_LOOKAHEAD_FRAMES: usize = 12_000;

/// Frames the producer keeps queued at `sample_rate`.
pub const fn lookahead_frames(sample_rate: u32) -> usize {
    let frames = (sample_rate as usize * LOOKAHEAD_MS).div_ceil(1000);
    if frames > MIN_LOOKAHEAD_FRAMES {
        frames
    } else {
        MIN_LOOKAHEAD_FRAMES
    }
}

/// Ring capacity at `sample_rate`: the full lookahead plus the chunk that
/// opens a wrapped loop pass, which may be queued past it.
fn ring_buffer_frames(sample_rate: u32) -> usize {
    RING_BUFFER_FRAMES.max(lookahead_frames(sample_rate) + CHUNK_FRAMES)
}

/// Bound on waiting for the callback to acknowledge a seek generation.
const ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// A seek that happens while the transport is playing may spend this long
/// reconstructing the skipped audio. Past it the destination starts with its
/// voices released: a jump must not hold the device silent for the whole gap.
const SEEK_PREROLL_BUDGET: std::time::Duration = std::time::Duration::from_millis(20);

/// The loop tail also needs time for the first audible block after the wrap.
const LOOP_PREROLL_BUDGET: std::time::Duration = std::time::Duration::from_millis(20);
const MAX_LOOP_HISTORY_FRAMES: u64 = 4 * CHUNK_FRAMES as u64;

/// MIDI channels and notes a lane can hold; the sounding set is one bit per
/// (channel, note) pair, so it never reallocates while rendering.
const SOUNDING_CHANNELS: usize = 16;
const SOUNDING_NOTES: usize = 128;
const SOUNDING_WORDS: usize = SOUNDING_CHANNELS * SOUNDING_NOTES / 64;

/// One lane's slice of the sounding-note bitset.
fn lane_sounding(words: &mut [u64], lane: usize) -> &mut [u64] {
    &mut words[lane * SOUNDING_WORDS..][..SOUNDING_WORDS]
}

/// Mark one (channel, note) pair as sounding or released.
fn set_sounding(words: &mut [u64], channel: u8, note: u8, on: bool) {
    if usize::from(channel) >= SOUNDING_CHANNELS || usize::from(note) >= SOUNDING_NOTES {
        return;
    }
    let index = usize::from(channel) * SOUNDING_NOTES + usize::from(note);
    let mask = 1u64 << (index % 64);
    let word = &mut words[index / 64];
    if on {
        *word |= mask;
    } else {
        *word &= !mask;
    }
}

/// Record a dispatched score event in the sounding set.
fn track_sounding(words: &mut [u64], message: &MidiMessage) {
    match message {
        MidiMessage::NoteOn {
            channel,
            note,
            velocity,
        } => set_sounding(words, *channel, *note, *velocity > 0),
        MidiMessage::NoteOff { channel, note } => set_sounding(words, *channel, *note, false),
        _ => {}
    }
}

/// Record a dispatched performance command in the sounding set.
fn track_sounding_command(
    words: &mut [u64],
    channel: u8,
    command: &oc_dsl::performance::ChannelCommand,
) {
    match command {
        oc_dsl::performance::ChannelCommand::NoteOn { note, velocity } => {
            set_sounding(words, channel, *note, *velocity > 0)
        }
        oc_dsl::performance::ChannelCommand::NoteOff { note, .. } => {
            set_sounding(words, channel, *note, false)
        }
        _ => {}
    }
}

/// Meter frames the producer may hold for the device: one per queued chunk,
/// which the lookahead bounds, plus the opening and seam chunks. Short loop
/// passes queue shorter chunks, so the pool never drops below a floor.
const fn max_pending_meters(sample_rate: u32) -> usize {
    let queued = lookahead_frames(sample_rate).div_ceil(CHUNK_FRAMES) + 2;
    if queued > 16 { queued } else { 16 }
}

/// Callback buffers of presentation delay between handing audio to the device
/// and hearing it. A device callback fills the buffer that plays one period
/// later, so the cursor has to trail the ring by that period (see
/// `docs/playback-latency.md`).
pub const DEVICE_LATENCY_BLOCKS: u64 = 1;

/// Warm-up lifecycle reported to the transport UI, and never a device start.
pub const WARM_IDLE: u8 = 0;
/// Warm-up is building sources.
pub const WARM_BUILDING: u8 = 1;
/// Warm-up is ready.
pub const WARM_READY: u8 = 2;

/// The one live-monitoring latency quantity: the device holds one callback
/// period of audio, and the live master path reports the rest.
pub fn monitor_latency_frames(device_buffer_frames: u64, chain_latency_frames: u64) -> u64 {
    device_buffer_frames * DEVICE_LATENCY_BLOCKS + chain_latency_frames
}

// ============================================================================
// Commands from main thread → render thread
// ============================================================================

/// A document can wait in the load queue while its directory is moved.
/// Standalone audio harnesses can also load a score directly from a directory.
pub enum LoadRoot {
    Document(crate::commands::shared::ProjectMedia),
    Directory(PathBuf),
}

impl LoadRoot {
    fn resolve(root: Option<Self>, project: &Project) -> Result<Option<PathBuf>, String> {
        match root {
            None => Ok(None),
            Some(Self::Directory(path)) => Ok(Some(path)),
            Some(Self::Document(media)) => Ok(media.for_score(project)?.map(PathBuf::from)),
        }
    }
}

/// Commands sent from the main thread to the render thread.
pub enum RenderCommand {
    #[cfg(test)]
    TestBarrier {
        entered: Sender<()>,
        release: Receiver<()>,
    },
    /// Replaces the seek preroll budget, so a test that checks which position
    /// plays does not depend on how fast this machine reconstructs the gap.
    #[cfg(test)]
    TestPrerollBudget(std::time::Duration),
    /// Start/resume rendering from a given sample position.
    Play {
        start_frame: u64,
        resume: bool,
        /// Play only up to this frame (a track preview's content bound).
        end_frame: Option<u64>,
    },
    /// Pause rendering (keep state for resume).
    Pause,
    /// Seek to a new position (flush buffer, re-render from there).
    Seek { frame: u64 },
    /// The handle attaches the first-block receipt to a queued seek.
    SeekWithTrace { frame: u64, seq: Option<u64> },
    /// Stop and reset everything.
    Stop,
    /// Project has changed — re-interpret and invalidate.
    ProjectChanged {
        project: Box<Project>,
        soundfont_path: PathBuf,
        /// Directory the project's relative media paths resolve against. The
        /// worker holds no panel state, so the load carries its own.
        root: Option<LoadRoot>,
        /// Pre-render the opening lookahead while stopped (warm-up on load).
        warm: bool,
    },
    /// Prepare a legacy track preview at its first requested frame.
    TrackPreviewChanged {
        project: Box<Project>,
        soundfont_path: PathBuf,
        root: Option<LoadRoot>,
        start_frame: u64,
    },
    SavedRackMacro {
        project: Box<Project>,
        soundfont_path: PathBuf,
        root: Option<LoadRoot>,
        warm: bool,
        edit: RackMacroEdit,
    },
    /// Mixer-only change: patch the live graph, never rebuild existing instruments.
    MixerChanged {
        project: Box<Project>,
        soundfont_path: PathBuf,
        /// Monotonic instant of the edit, for the lane-build measurement.
        requested_ns: u64,
    },
    /// FX-chain-only change: patch the affected effect chains in the live graph.
    /// Instruments, sounding voices, the ring and the playhead stay untouched.
    ChainChanged {
        project: Box<Project>,
        soundfont_path: PathBuf,
    },
    /// Retire the temporary value after the queued saved edit has been applied.
    EndPresetMacroPreview {
        preset: String,
        index: u8,
        token: oc_engine::touch::TouchToken,
    },
    /// Point the analyser at one node, or stop it with None.
    Spectrum { target: Option<String> },
    /// The click's level and count-in choice.
    Click { settings: ClickSettings },
    /// Emit this count-in before the timeline starts.
    CountIn { plan: CountInPlan },
    /// Pruned lanes finished building on the source worker; splice them in.
    SourcesBuilt { epoch: u64, lanes: Vec<BuiltLane> },
    /// A source worker build failed; the load error is published and playback stops.
    SourceBuildFailed { epoch: u64, error: String },
    /// A lane deferred by a load finished building in the background.
    LaneLoaded {
        generation: u64,
        lane: usize,
        built: Box<lane_build::Lane>,
    },
    /// A deferred lane failed to build; the load error is published.
    LaneLoadFailed {
        generation: u64,
        lane: usize,
        error: String,
    },
    /// Shutdown the render thread.
    Shutdown,
}

/// A count-in being emitted: the plan and how much of it has sounded.
struct CountInState {
    plan: CountInPlan,
    emitted: u64,
}

/// Result of an FX-chain edit on a loaded project.
enum ChainOutcome {
    /// The affected chains were patched; sources and the playhead untouched.
    Patched { chains: u64 },
    /// The document could not be absorbed by a chain patch; it was reloaded.
    Reloaded,
}

/// Result of a mixer edit on a loaded project.
enum MixerOutcome {
    /// Graph patched in place; instruments and timeline untouched.
    Patched,
    /// The project had to be reloaded (no live graph).
    Reloaded,
    /// Pruned lanes are being built on the source worker.
    NeedsSources { tracks: Vec<usize> },
}

/// How one lane's instrument was built, kept so a lane that cannot rewind can
/// be rebuilt without resolving the project graph again.
#[derive(Clone)]
pub(crate) struct LaneSpec {
    pub preset: Option<oc_dsl::ast::PresetDef>,
    pub params: Vec<(String, oc_dsl::ast::ParamValue)>,
    pub performance: bool,
    pub smart_disable: bool,
}

/// One pruned lane instantiated off the render thread, ready to splice in.
pub(crate) struct BuiltLane {
    pub target: usize,
    pub source: SmartSource,
    pub chain: oc_engine::graph::EffectChain,
    pub events: Vec<MidiEvent>,
    pub spec: LaneSpec,
}

/// A mixed chunk's meters, held until the device reaches that audio.
struct PendingMeters {
    /// Stream frame where the chunk starts; it is released one device block
    /// into the cursor, when the device plays it.
    due_frame: u64,
    frame: crate::meters::MeterFrame,
}

/// Work for the source worker.
enum SourceWork {
    /// Build the lanes of tracks the mixer made audible.
    Tracks(Box<SourceBuildRequest>),
    /// Build one lane a load deferred.
    Lane(Box<LaneLoadRequest>),
}

/// One deferred lane to build in the background.
struct LaneLoadRequest {
    generation: u64,
    lane: usize,
    project: Arc<Project>,
    preset_definitions: Arc<Vec<oc_dsl::ast::PresetDef>>,
    tracks: Arc<Vec<oc_dsl::ast::Track>>,
    events: Vec<MidiMessage>,
    silent: bool,
    soundfont_path: PathBuf,
    sample_rate: u32,
    root: Option<PathBuf>,
    workers: oc_engine::render_parallel::RenderWorkerOptions,
    instantiations: Arc<AtomicU64>,
}

impl LaneLoadRequest {
    fn build(&self) -> Result<lane_build::Lane, String> {
        let track = self
            .tracks
            .get(self.lane)
            .ok_or_else(|| format!("Deferred lane {} is not in the project", self.lane))?;
        let preset = self
            .project
            .presets
            .iter()
            .find(|preset| Some(&preset.name) == track.preset.as_ref());
        let events = self.events.iter().collect::<Vec<_>>();
        lane_build::build_lane(lane_build::LaneInput {
            assets: &mut Default::default(),
            project: &self.project,
            preset_definitions: &self.preset_definitions,
            track,
            preset,
            soundfont_path: &self.soundfont_path,
            sample_rate: self.sample_rate,
            root: self.root.as_deref(),
            events: &events,
            silent: self.silent,
            score_scope: SoundFontScoreScope::Open,
            performance: None,
            workers: self.workers,
            instantiations: &self.instantiations,
        })
    }
}

/// A request for the source worker to build lanes for hot-added tracks.
struct SourceBuildRequest {
    epoch: u64,
    worker_options: oc_engine::render_parallel::RenderWorkerOptions,
    project: Project,
    tracks: Vec<usize>,
    soundfont_path: PathBuf,
    sample_rate: u32,
    instrument_instantiations: Arc<AtomicU64>,
    /// Directory a hot-added lane's relative preset assets resolve against.
    root: Option<PathBuf>,
}

// ============================================================================
// Shared state (lock-free, between render thread and audio callback)
// ============================================================================

/// A session loop region in frames. Playback reads it; offline render never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopRegion {
    pub start: u64,
    pub end: u64,
}

impl LoopRegion {
    fn needs_event_history(&self) -> bool {
        let length = self.end.saturating_sub(self.start);
        self.start > MAX_LOOP_HISTORY_FRAMES.min(length.saturating_mul(4))
    }

    /// The frame playback jumps back to once `cursor` reaches the region end.
    ///
    /// `playback_end` bounds the region: audio past the project end does not
    /// exist, so a region that reaches past it wraps at the last frame instead.
    /// A region with nothing left to play (its start is at or past the project
    /// end) returns `None`, so playback stops normally.
    pub fn wrap_target(&self, cursor: u64, playback_end: u64) -> Option<u64> {
        let end = self.end.min(playback_end);
        (end > self.start && cursor >= end).then_some(self.start)
    }
}

/// A start/end frame pair that a reader never sees half-written.
///
/// The writer takes the version counter, stores both frames, and releases it.
/// A reader compares the counter across its two loads, so it can only return a
/// pair one writer stored. The callback reads this without a lock; a read that
/// keeps losing the race reports no pair, which costs one callback's picture
/// update and no audio. Only command and render threads write, never the
/// callback, so a writer's short spin is acceptable.
struct AtomicPair {
    /// Odd while a write is in flight.
    version: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
}

/// How many times a reader retries a pair that changed underneath it.
const PAIR_READ_ATTEMPTS: u32 = 4;

impl AtomicPair {
    fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            start: AtomicU64::new(0),
            end: AtomicU64::new(0),
        }
    }

    /// Publish `region` and return the pair it replaced.
    ///
    /// The replaced value is read before the write: with one writer it is exact,
    /// and with two it is the pair that was visible when this write began.
    fn store(&self, region: Option<LoopRegion>) -> Option<LoopRegion> {
        let previous = self.load();
        let mut version = self.version.load(Ordering::Acquire);
        loop {
            if version.is_multiple_of(2)
                && let Ok(claimed) = self.version.compare_exchange(
                    version,
                    version + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
            {
                version = claimed;
                break;
            }
            std::hint::spin_loop();
            version = self.version.load(Ordering::Acquire);
        }
        let (start, end) = region.map_or((0, 0), |region| (region.start, region.end));
        self.start.store(start, Ordering::Relaxed);
        self.end.store(end, Ordering::Relaxed);
        self.version
            .store(version.wrapping_add(2), Ordering::Release);
        previous
    }

    /// The pair, or `None` when no region is set or the reader kept losing.
    fn load(&self) -> Option<LoopRegion> {
        for _ in 0..PAIR_READ_ATTEMPTS {
            let version = self.version.load(Ordering::Acquire);
            if version % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let start = self.start.load(Ordering::Acquire);
            let end = self.end.load(Ordering::Acquire);
            if self.version.load(Ordering::Acquire) == version {
                return (end != 0).then_some(LoopRegion { start, end });
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// A loop pass that stops mid-waveform steps, so the last frames of a pass that
/// ends at the region boundary fade out. `bounded` marks a preview render whose
/// end is not the loop region.
fn fade_closed_loop_pass(
    chunk: &mut [f32],
    cursor: u64,
    playback_end: u64,
    region: Option<LoopRegion>,
    bounded: bool,
) {
    let Some(region) = region else {
        return;
    };
    if bounded || cursor < region.end.min(playback_end) {
        return;
    }
    crate::audio::fade_out_tail(chunk, chunk.len());
}

/// A pending project owns the next load result. A failure on the graph it
/// replaces can still arrive between enqueue and dispatch.
#[derive(Default)]
struct WorkerReport {
    queued: usize,
    build_generation: Option<u64>,
    error: Option<WorkerFailure>,
    interrupted: Option<InterruptedRun>,
}

enum WorkerFailure {
    Interrupted(String),
    Other(String),
}

struct InterruptedRun {
    run: u64,
    reason: String,
}

impl WorkerReport {
    /// A load that starts after another document was queued cannot claim
    /// progress for that newer document, even if its scope is newer.
    fn begin_build(&mut self, generation: u64) {
        self.build_generation = (self.queued == 0).then_some(generation);
    }

    fn fail(&mut self, error: String, interrupted_run: Option<u64>) {
        self.error = Some(if let Some(run) = interrupted_run {
            self.interrupted = Some(InterruptedRun {
                run,
                reason: error.clone(),
            });
            WorkerFailure::Interrupted(error)
        } else {
            // A later load diagnostic must not erase an interrupted run.
            WorkerFailure::Other(error)
        });
    }

    fn load_error(&self) -> Option<String> {
        if self.queued != 0 {
            return None;
        }
        self.failure_reason()
    }

    fn failure_reason(&self) -> Option<String> {
        match self.error.as_ref()? {
            WorkerFailure::Interrupted(reason) | WorkerFailure::Other(reason) => {
                Some(reason.clone())
            }
        }
    }
}

pub struct StreamingPlayback {
    /// Ring buffer consumer (audio callback reads from here).
    /// Wrapped in UnsafeCell because the audio callback needs &mut access
    /// while the struct is behind Arc (shared reference).
    /// SAFETY: Only the audio callback thread ever accesses this field.
    consumer: UnsafeCell<rtrb::Consumer<f32>>,
    /// True if the render thread is actively producing audio
    pub active: AtomicBool,
    /// Immediate consumer gate owned by command intent, never by queued worker Play.
    pub output_suspended: AtomicBool,
    device_progress: device_progress::DeviceProgress,
    /// Latency the live master path reports (pre-master PDC + master chain).
    /// Written by the render thread after every mixed chunk.
    pub chain_latency_frames: Arc<AtomicU64>,
    /// Frames per device callback, as measured by the audio callback.
    pub device_buffer_frames: AtomicU64,
    /// Total duration in frames
    pub total_frames: AtomicU64,
    output_end_frames: AtomicU64,
    /// Set to true once the first chunk is available (play can start)
    pub ready: AtomicBool,
    pub waiting_for_clip: AtomicBool,
    /// Set to true when ProjectChanged has been fully processed (renderers ready).
    /// Cleared when a new ProjectChanged is sent.
    pub project_loaded: AtomicBool,
    /// Warm-up lifecycle: `WARM_IDLE`, `WARM_BUILDING` or `WARM_READY`.
    pub warm_state: AtomicU8,
    /// Project loads performed by the render thread (diagnostics and tests).
    pub project_loads: AtomicU64,
    /// Position generation of the latest successful Play. Seeks and rejected
    /// starts advance the queue but do not publish a new playback run.
    pub play_applied: AtomicU64,
    /// Play/Seek intent is published before enqueue; callbacks wait until all
    /// position requests have been applied, even if an older ring is active.
    pub position_requested: AtomicU64,
    pub position_applied: AtomicU64,
    /// Instrument instances constructed by the render thread (diagnostics and tests).
    pub instrument_instantiations: Arc<AtomicU64>,
    /// Chain documents the audio side has handed over. The audio side waits for
    /// the previous one to land, so a drag cannot queue a patch per input event.
    pub chain_requests: AtomicU64,
    /// Chain documents the render thread has applied.
    pub chain_applied: AtomicU64,
    /// Effect chains rebuilt or faded in place (diagnostics and tests).
    pub chain_patches: AtomicU64,
    /// Held notes across every lane after the last chunk (tests).
    #[cfg(test)]
    pub sounding_voices: Arc<AtomicU64>,
    /// Main/render-thread diagnostic only; the audio callback never locks this.
    worker_report: Arc<Mutex<WorkerReport>>,
    /// The producer publishes the boundary of the previous generation
    /// before advancing seek_generation. Only the consumer acknowledges it.
    pub seek_generation: AtomicU64,
    pub callback_generation: AtomicU64,
    // Absolute interleaved sample counts, independent of looping, count-in
    // and timeline position. Each counter has one writer for this ring.
    ring_written: AtomicU64,
    ring_consumed: AtomicU64,
    stale_through: AtomicU64,
    /// When true, audio callback outputs silence (used during cursor scrub).
    /// The render thread keeps running so resume is instant after unmute.
    pub muted: AtomicBool,
    /// Callbacks that wanted audio but found the ring short; diagnostics and tests.
    pub underruns: AtomicU64,
    /// Playable lanes in the render graph (one per source, not per project track).
    pub active_sources: AtomicU64,
    /// Count-in frames this run sounds before the timeline starts. It stays
    /// set for the run so the reported playhead can hold at the record start.
    pub count_in_frames: AtomicU64,
    /// Timeline frame the count-in ends at; the playhead sits here until it does.
    pub count_in_start: AtomicU64,
    /// Device-consumed timeline frames for the current Play, across loop wraps.
    take_start_frame: AtomicU64,
    take_start_run: AtomicU64,
    /// The output stream reported a backend error; the transport must stop
    /// claiming to play until a new stream is opened.
    pub stream_failed: AtomicBool,
    /// Reason of the last stream failure, taken by the transport snapshot.
    pub stream_error: Mutex<Option<String>>,
    /// Gain-reduction and peak meters published by the render thread.
    pub meters: Arc<MeterHub>,
    /// Live per-parameter touch overrides; offline renders never see this.
    pub touch: Arc<oc_engine::touch::TouchRegistry>,
    midi_cc: Option<Arc<MidiControlInput>>,
    preset_macros: Option<Arc<PresetMacroInput>>,
    /// Session loop region in frames. The pair is one value: a reader never
    /// pairs one edit's start with another edit's end.
    loop_region: AtomicPair,
    loop_enabled: AtomicBool,
    /// Where an armed pass ends and the pass after it starts. The callback
    /// wraps the playhead here, because a wrap keeps the ring running instead
    /// of flushing it, so the picture has to follow the audio.
    loop_seam: AtomicPair,
    /// Bumped when the loop changes. The ring can hold the head of a wrapped
    /// pass, which belongs to the old transport state once the loop changes,
    /// so the render thread discards it and rebuilds from where the audio is.
    pub(crate) loop_generation: AtomicU64,
    /// Press-to-first-block trace for the current start. Atomics only, so the
    /// audio callback can stamp it without allocating or locking.
    pub first_block: Arc<FirstBlock>,
}

impl StreamingPlayback {
    fn mark_project_loaded(&self) {
        // Serialize publication with enqueue so an older load cannot finish
        // a newer request while the worker still has it in the queue.
        let mut report = self.worker_report.lock().unwrap();
        if report.queued == 0 {
            // A mixer or chain edit can rebuild a discarded graph without
            // a ProjectChanged command. The interrupted run remains separate.
            report.error = None;
            self.project_loaded.store(true, Ordering::Release);
        }
    }

    /// Get the consumer pointer.
    /// SAFETY: Caller must guarantee single-threaded access (only from audio callback).
    pub unsafe fn consumer_ptr(&self) -> *mut rtrb::Consumer<f32> {
        self.consumer.get()
    }

    /// Account for a committed read by the sole consumer, including paired
    /// audition and count-in. The timeline cursor cannot serve as a ring index.
    pub(crate) fn consumed_samples(&self, samples: usize) {
        let read = self.ring_consumed.load(Ordering::Relaxed);
        self.ring_consumed
            .store(read.wrapping_add(samples as u64), Ordering::Relaxed);
    }

    /// The producer may already have queued a count-in or resumed after
    /// ACK_TIMEOUT. Only discard the prefix that predates the position change.
    pub(crate) fn acknowledge_seek(&self, generation: u64, consumer: &mut rtrb::Consumer<f32>) {
        // The caller acquires seek_generation before reading this boundary.
        // A concurrent newer seek may retire more audio, never less. Its
        // generation still needs a separate acknowledgement.
        let end = self.stale_through.load(Ordering::Relaxed);
        let read = self.ring_consumed.load(Ordering::Relaxed);
        let stale = end.wrapping_sub(read);
        if stale > 0 {
            if stale > consumer.slots() as u64 {
                return;
            }
            let Ok(chunk) = consumer.read_chunk(stale as usize) else {
                return;
            };
            chunk.commit_all();
            self.ring_consumed.store(end, Ordering::Relaxed);
        }
        self.callback_generation
            .store(generation, Ordering::Release);
    }

    /// Frames the picture trails the ring by so it matches the sound: the
    /// device period plus the latency of the live master path.
    pub fn monitor_latency_frames(&self) -> u64 {
        monitor_latency_frames(
            self.device_buffer_frames.load(Ordering::Acquire),
            self.chain_latency_frames.load(Ordering::Acquire),
        )
    }

    /// Take the reason of a dead output stream, if one was reported.
    pub fn take_stream_failure(&self) -> Option<String> {
        if !self.stream_failed.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.stream_error
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    /// Timeline position: the count-in is not part of it, so the cursor never
    /// moves while the count-in sounds.
    pub fn timeline_frames(&self) -> u64 {
        self.progress().cursor.load(Ordering::Acquire)
    }

    /// The pass has played out: its cursor reached the frame the run ends at.
    ///
    /// The producer may park on an empty pass while the ring still drains, so
    /// this is the end-of-stream signal the audio callback reads: an empty ring
    /// after this frame is the end of the program, not a starve. Atomics only;
    /// safe from the audio callback.
    pub fn has_played_out(&self) -> bool {
        let total = self.total_frames.load(Ordering::Acquire);
        let end = self.output_end_frames.load(Ordering::Acquire).max(total);
        end > 0 && self.timeline_frames() >= end
    }

    /// Exact output boundary published by the current run, including its drain.
    pub(crate) fn run_output_end_frame(&self) -> u64 {
        self.output_end_frames.load(Ordering::Acquire)
    }

    /// Playback position of the audio currently leaving the device.
    ///
    /// A run with a count-in holds at its record start until the first timeline
    /// audio reaches the device, then trails the cursor by the monitor latency.
    /// The count-in sounds ahead of the timeline and must not move the picture.
    pub fn audible_frames(&self) -> u64 {
        let timeline = self.timeline_frames();
        let latency = self.monitor_latency_frames();
        if self.count_in_frames.load(Ordering::Acquire) == 0 {
            return timeline.saturating_sub(latency);
        }
        let start = self.count_in_start.load(Ordering::Acquire);
        if timeline < start {
            // A loop wrapped back before the record start: the count-in hold
            // belongs to the head of the run, not to this pass.
            return timeline.saturating_sub(latency);
        }
        start + (timeline - start).saturating_sub(latency)
    }

    fn publish_play_run(&self, start_frame: u64, run: u64) {
        self.take_start_run.store(0, Ordering::SeqCst);
        self.device_progress.publish(
            self.seek_generation.load(Ordering::Acquire),
            Some(start_frame),
        );
        self.take_start_frame.store(start_frame, Ordering::SeqCst);
        self.play_applied.store(run, Ordering::SeqCst);
        self.take_start_run.store(run, Ordering::SeqCst);
    }

    pub(crate) fn progress(&self) -> &device_progress::RunProgress {
        self.device_progress.latest()
    }

    pub(crate) fn enter_device_run(
        &self,
        generation: u64,
    ) -> Option<device_progress::DeviceRun<'_>> {
        self.device_progress.enter(generation)
    }

    pub(crate) fn unwrapped_take_frame(&self) -> u64 {
        let run = self.play_applied.load(Ordering::SeqCst);
        let progress = self.progress();
        if run == 0
            || progress.take_run.load(Ordering::SeqCst) != run
            || self.take_start_run.load(Ordering::SeqCst) != run
        {
            return 0;
        }
        let start = self.take_start_frame.load(Ordering::SeqCst);
        let frames = progress.take_frames.load(Ordering::SeqCst);
        if progress.take_run.load(Ordering::SeqCst) != run
            || self.take_start_run.load(Ordering::SeqCst) != run
            || self.play_applied.load(Ordering::SeqCst) != run
        {
            return 0;
        }
        start.saturating_add(frames.saturating_sub(self.monitor_latency_frames()))
    }

    /// Arm or clear the session loop region. `None` also disarms Loop, so a
    /// cleared region never leaves a toggle claiming it will wrap.
    pub fn set_loop_region(&self, region: Option<LoopRegion>) {
        let changed = self.loop_region.store(region) != region;
        if region.is_none() {
            self.loop_enabled.store(false, Ordering::Release);
        }
        // A new region has not wrapped yet, and the pass already queued for the
        // old one is no longer the audio the transport describes.
        let queued = self.publish_loop_seam(None);
        if changed || queued {
            self.invalidate_loop_pass();
        }
    }

    pub fn set_loop_enabled(&self, enabled: bool) {
        // A region is required; the control layer refuses the alternative.
        let armed = enabled && self.loop_region.load().is_some();
        let changed = self.loop_enabled.swap(armed, Ordering::Release) != armed;
        let mut queued = false;
        if !armed {
            queued = self.publish_loop_seam(None);
        }
        if changed || queued {
            self.invalidate_loop_pass();
        }
    }

    /// Ask the render thread to drop the queued pass and rebuild from the
    /// audible position. The callback flushes the ring on the new seek
    /// generation, so no audio from the previous transport state is heard.
    fn invalidate_loop_pass(&self) {
        self.loop_generation.fetch_add(1, Ordering::Release);
    }

    /// Publish the seam the callback wraps the playhead at. `None` clears it, so
    /// a disarmed loop never moves the picture. Returns whether a seam was
    /// already published, because dropping one invalidates queued audio.
    fn publish_loop_seam(&self, seam: Option<LoopRegion>) -> bool {
        self.loop_seam.store(seam).is_some()
    }

    /// The seam playback last wrapped at, or `None` while it has none to wrap.
    pub fn loop_seam(&self) -> Option<LoopRegion> {
        self.loop_seam.load()
    }

    pub fn loop_enabled(&self) -> bool {
        self.loop_enabled.load(Ordering::Acquire)
    }

    pub fn loop_region(&self) -> Option<LoopRegion> {
        self.loop_region.load()
    }

    /// The region playback actually wraps on: a drawn but disarmed region never
    /// ends a pass, so it never fades one.
    pub fn armed_loop_region(&self) -> Option<LoopRegion> {
        self.loop_enabled().then(|| self.loop_region()).flatten()
    }

    /// Where playback must jump back to, or `None` when it keeps playing.
    #[cfg(test)]
    pub fn loop_wrap(&self, cursor: u64, playback_end: u64) -> Option<u64> {
        if !self.loop_enabled() {
            return None;
        }
        self.loop_region()?.wrap_target(cursor, playback_end)
    }
}

// SAFETY: StreamingPlayback is shared via Arc between the main thread and the
// audio callback thread. The `consumer` (UnsafeCell) field is only ever accessed
// from the audio callback thread (single reader guarantee required by rtrb).
// The atomic fields are inherently Sync.
unsafe impl Sync for StreamingPlayback {}
// SAFETY: ownership transfer preserves the sole callback consumer; all shared
// control fields are atomic, and the ring producer has a separate endpoint.
unsafe impl Send for StreamingPlayback {}

// ============================================================================
// Render thread handle (held by AudioState)
// ============================================================================

pub struct RenderThreadHandle {
    pub cmd_tx: Sender<RenderCommand>,
    pub playback: Arc<StreamingPlayback>,
    thread: Option<JoinHandle<()>>,
    source_builder: Option<JoinHandle<()>>,
    /// Test-only delay priced into every source-worker build of this handle.
    #[cfg(test)]
    pub test_build_delay_ms: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    /// Producer side (only used to create the ring buffer; not accessed after spawn)
    _producer_moved: bool,
}

#[cfg(test)]
pub(crate) fn callback_fixture() -> (rtrb::Producer<f32>, Arc<StreamingPlayback>) {
    let (mut producer, consumer) = rtrb::RingBuffer::new(64);
    let playback = Arc::new(streaming_playback(consumer));
    playback.active.store(true, Ordering::Release);
    playback.publish_play_run(0, 1);
    write_ring_chunk(&playback, &mut producer, &[0.25; 8]);
    (producer, playback)
}

#[cfg(test)]
pub(crate) fn replace_callback_run(
    playback: &StreamingPlayback,
    producer: &mut rtrb::Producer<f32>,
    start: u64,
) {
    // More changes than progress slots while the consumer is suspended.
    for _ in 0..5 {
        invalidate_playback_buffer(playback);
    }
    playback.publish_play_run(start, 2);
    playback
        .first_block
        .begin_at(crate::first_block::now_ns(), StartPath::Seek);
    write_ring_chunk(playback, producer, &[0.75; 16]);
}

/// The shared player state, built once per render thread and by callback tests.
fn streaming_playback(consumer: rtrb::Consumer<f32>) -> StreamingPlayback {
    StreamingPlayback {
        consumer: UnsafeCell::new(consumer),
        active: AtomicBool::new(false),
        output_suspended: AtomicBool::new(false),
        device_progress: Default::default(),
        chain_latency_frames: Arc::new(AtomicU64::new(0)),
        device_buffer_frames: AtomicU64::new(0),
        total_frames: AtomicU64::new(0),
        output_end_frames: AtomicU64::new(0),
        ready: AtomicBool::new(false),
        waiting_for_clip: AtomicBool::new(false),
        project_loaded: AtomicBool::new(false),
        warm_state: AtomicU8::new(WARM_IDLE),
        project_loads: AtomicU64::new(0),
        play_applied: AtomicU64::new(0),
        position_requested: AtomicU64::new(0),
        position_applied: AtomicU64::new(0),
        instrument_instantiations: Arc::new(AtomicU64::new(0)),
        chain_requests: AtomicU64::new(0),
        chain_applied: AtomicU64::new(0),
        chain_patches: AtomicU64::new(0),
        #[cfg(test)]
        sounding_voices: Arc::new(AtomicU64::new(0)),
        worker_report: Arc::default(),
        seek_generation: AtomicU64::new(0),
        callback_generation: AtomicU64::new(0),
        ring_written: AtomicU64::new(0),
        ring_consumed: AtomicU64::new(0),
        stale_through: AtomicU64::new(0),
        muted: AtomicBool::new(false),
        underruns: AtomicU64::new(0),
        active_sources: AtomicU64::new(0),
        count_in_frames: AtomicU64::new(0),
        count_in_start: AtomicU64::new(0),
        take_start_frame: AtomicU64::new(0),
        take_start_run: AtomicU64::new(0),
        stream_failed: AtomicBool::new(false),
        stream_error: Mutex::new(None),
        meters: Arc::new(MeterHub::new()),
        touch: Arc::new(oc_engine::touch::TouchRegistry::new()),
        midi_cc: None,
        preset_macros: None,
        loop_region: AtomicPair::new(),
        loop_enabled: AtomicBool::new(false),
        loop_seam: AtomicPair::new(),
        loop_generation: AtomicU64::new(0),
        first_block: Arc::new(FirstBlock::new()),
    }
}

enum Startup {
    Normal(SoundFontScoreScope),
    Clip(clip_prime::Prime),
}

impl RenderThreadHandle {
    /// Spawn a standalone worker, including for audition projects.
    pub fn spawn(sample_rate: u32) -> Self {
        Self::spawn_worker(
            sample_rate,
            None,
            None,
            Startup::Normal(SoundFontScoreScope::Open),
        )
    }

    /// Spawn the editor worker that owns the full arrangement.
    pub(crate) fn spawn_with_controls(
        sample_rate: u32,
        midi_cc: Option<Arc<MidiControlInput>>,
        preset_macros: Option<Arc<PresetMacroInput>>,
    ) -> Self {
        Self::spawn_worker(
            sample_rate,
            midi_cc,
            preset_macros,
            Startup::Normal(SoundFontScoreScope::Fixed),
        )
    }

    fn spawn_worker(
        sample_rate: u32,
        midi_cc: Option<Arc<MidiControlInput>>,
        preset_macros: Option<Arc<PresetMacroInput>>,
        startup: Startup,
    ) -> Self {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (build_tx, build_rx) = std::sync::mpsc::channel();

        // Create ring buffer (stereo interleaved, so capacity * 2 floats)
        let (producer, consumer) = rtrb::RingBuffer::new(ring_buffer_frames(sample_rate) * 2);

        let playback = Arc::new(StreamingPlayback {
            midi_cc,
            preset_macros,
            ..streaming_playback(consumer)
        });

        let playback_clone = Arc::clone(&playback);
        let render_build_tx = build_tx.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        #[cfg(test)]
        let test_build_delay_ms = Arc::new(AtomicU64::new(0));
        let builder = SourceBuilder {
            requests: build_rx,
            cmd_tx: cmd_tx.clone(),
            shutdown: Arc::clone(&shutdown),
            #[cfg(test)]
            delay_ms: Arc::clone(&test_build_delay_ms),
        };
        let source_builder = std::thread::Builder::new()
            .name("ocp-source-build".into())
            .spawn(move || builder.run())
            .expect("Failed to spawn source build thread");
        let thread = std::thread::Builder::new()
            .name("ocp-render".into())
            .spawn(move || {
                render_loop(
                    cmd_rx,
                    producer,
                    playback_clone,
                    sample_rate,
                    worker_shutdown,
                    render_build_tx,
                    startup,
                );
                log::info!("[render_thread] Render worker stopped");
            })
            .expect("Failed to spawn render thread");

        Self {
            cmd_tx,
            playback,
            thread: Some(thread),
            source_builder: Some(source_builder),
            #[cfg(test)]
            test_build_delay_ms,
            shutdown,
            _producer_moved: true,
        }
    }

    /// Send a command to the render thread.
    pub fn send(&self, cmd: RenderCommand) {
        let _ = self.try_send(cmd);
    }

    /// A start needs to know whether a worker still owns the receiver.
    pub(crate) fn try_send(&self, cmd: RenderCommand) -> Result<(), String> {
        // Retire at request time: a queued Stop must not clear a newer touch
        // admitted while the worker is still handling an older command.
        match &cmd {
            RenderCommand::Stop | RenderCommand::Shutdown => self.playback.touch.clear(),
            RenderCommand::Pause => self.playback.touch.release_all_owned(),
            _ => {}
        }
        if matches!(
            &cmd,
            RenderCommand::Play { .. }
                | RenderCommand::Seek { .. }
                | RenderCommand::SeekWithTrace { .. }
        ) {
            self.playback
                .position_requested
                .fetch_add(1, Ordering::AcqRel);
        }
        match &cmd {
            RenderCommand::Pause | RenderCommand::Stop | RenderCommand::Shutdown => {
                self.playback
                    .output_suspended
                    .store(true, Ordering::Release);
            }
            RenderCommand::Play { .. } => {
                self.playback
                    .output_suspended
                    .store(false, Ordering::Release);
            }
            _ => {}
        }
        if matches!(
            &cmd,
            RenderCommand::ProjectChanged { .. }
                | RenderCommand::TrackPreviewChanged { .. }
                | RenderCommand::SavedRackMacro { .. }
        ) {
            let mut report = self.playback.worker_report.lock().unwrap();
            report.queued += 1;
            report.build_generation = None;
            self.playback.project_loaded.store(false, Ordering::Release);
        }
        let cmd = match cmd {
            RenderCommand::Seek { frame } => RenderCommand::SeekWithTrace {
                frame,
                seq: (self.playback.first_block.path() == StartPath::Seek
                    && !self.playback.output_suspended.load(Ordering::Acquire))
                .then(|| self.playback.first_block.seq()),
            },
            cmd => cmd,
        };
        self.cmd_tx
            .send(cmd)
            .map_err(|_| "The playback worker stopped".into())
    }

    /// Wait until the render thread has produced at least one chunk (test helper).
    /// Returns false if timeout or thread died.
    #[cfg(test)]
    pub fn wait_ready(&self, timeout: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while !self.playback.ready.load(Ordering::Acquire) {
            if start.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        true
    }

    /// Wait until the render thread has finished processing ProjectChanged.
    /// Returns the load failure rather than misreporting it as a timeout.
    #[cfg(test)]
    pub fn wait_project_loaded(&self, timeout: std::time::Duration) -> Result<(), String> {
        let start = std::time::Instant::now();
        while !self.playback.project_loaded.load(Ordering::Acquire) {
            if let Some(error) = self.load_error() {
                return Err(error);
            }
            if start.elapsed() > timeout {
                return Err("Render thread timed out loading project".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(())
    }

    pub(crate) fn current_build(&self) -> Option<crate::build_progress::BuildSnapshot> {
        let generation = self
            .playback
            .worker_report
            .lock()
            .unwrap()
            .build_generation?;
        crate::build_progress::snapshot().filter(|snapshot| snapshot.generation == generation)
    }

    /// Reason the last project load failed, if it did.
    pub fn load_error(&self) -> Option<String> {
        self.playback.worker_report.lock().unwrap().load_error()
    }

    /// A successful live edit can replace a failed graph without restarting
    /// its run. Only that run's transport should see the interruption.
    pub(crate) fn poll_transport_error(&self, pending_play: Option<u64>) -> Option<String> {
        let mut report = self.playback.worker_report.lock().unwrap();
        if report.error.is_some() || !self.playback.project_loaded.load(Ordering::Acquire) {
            // A queued edit may recover the graph before the worker reaches
            // this Play. A rejected Play still reports the fault after its ack.
            if let Some(request) = pending_play
                && matches!(report.error, Some(WorkerFailure::Interrupted(_)))
                && self.playback.position_applied.load(Ordering::Acquire) < request
            {
                return None;
            }
            return report.load_error();
        }
        // The transport retains the status until the next manual action.
        let interrupted = report.interrupted.take()?;
        let run =
            pending_play.unwrap_or_else(|| self.playback.play_applied.load(Ordering::Acquire));
        (run == interrupted.run && !self.playback.output_suspended.load(Ordering::Acquire))
            .then_some(interrupted.reason)
    }

    /// Live touch state shared with the GUI commands.
    pub fn touch(&self) -> Arc<oc_engine::touch::TouchRegistry> {
        Arc::clone(&self.playback.touch)
    }
}

impl RenderThreadHandle {
    fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.playback.active.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(RenderCommand::Shutdown);
    }

    /// Signal every graph before waiting. A builder can still own a native
    /// lane after its render loop exits, so wait for both thread handles.
    pub(crate) fn shutdown_for_exit(
        mut renderers: Vec<Self>,
        deadline: std::time::Instant,
        mut poll: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut workers = Vec::with_capacity(renderers.len() * 2);
        for renderer in &mut renderers {
            renderer.request_shutdown();
            workers.extend(renderer.thread.take());
            workers.extend(renderer.source_builder.take());
        }

        wait_for_exit(
            deadline,
            || workers.iter().all(JoinHandle::is_finished),
            &mut poll,
        )?;
        for worker in workers {
            worker
                .join()
                .map_err(|_| "An audio worker failed during shutdown".to_owned())?;
        }
        Ok(())
    }
}

pub(crate) fn wait_for_exit(
    deadline: std::time::Instant,
    finished: impl Fn() -> bool,
    mut poll: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    while !finished() {
        poll()?;
        if finished() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            // A stuck foreign call retains ownership until process termination.
            return Err(
                "Native work did not finish during shutdown; its ownership remains retained".into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    Ok(())
}

impl Drop for RenderThreadHandle {
    fn drop(&mut self) {
        self.request_shutdown();
        // Project replacement runs on the UI thread. The worker owns its source
        // instances and ring producer, so let it finish any in-flight plugin call
        // and destroy them itself. Joining here freezes the UI during slow loads.
        // A stuck third-party call cannot be forcibly cancelled safely in-process.
        drop(self.thread.take());
        drop(self.source_builder.take());
    }
}

// ============================================================================
// The render loop (runs on background thread)
// ============================================================================

/// Each pattern with an explicit preset owns a source lane. Audio is summed into
/// its original track before that track's routing/effects, never another synth.
pub(crate) fn split_source_lanes(project: &Project) -> Result<(Project, Vec<usize>), String> {
    let plan = oc_engine::source_lanes::plan(project)?;
    Ok((plan.project.into_owned(), plan.targets))
}

// Native performance is scheduled separately, so the MIDI interpreter reads
// only the score portions of the lanes.
fn score_without_performance(project: &Project) -> Cow<'_, Project> {
    if project
        .tracks
        .iter()
        .all(|track| track.performance.is_none())
    {
        return Cow::Borrowed(project);
    }
    let mut score = project.clone();
    for track in &mut score.tracks {
        track.performance = None;
    }
    Cow::Owned(score)
}

fn lane_note_spans(events: &[MidiEvent], indices: &[usize]) -> deferred_lanes::NoteSpans {
    deferred_lanes::NoteSpans::of(indices.iter().map(|&index| &events[index]))
}

/// Note-bearing sources keep their instrument; a clip-only track does not need one.
fn is_musical_event(event: &MidiMessage) -> bool {
    matches!(
        event,
        MidiMessage::NoteOn { .. } | MidiMessage::NoteOff { .. } | MidiMessage::NativeVoice(_)
    )
}

/// True when a lane's audio comes only from clip lanes on its track.
fn clip_only_lane(
    owner: &oc_dsl::ast::Track,
    lane: &oc_dsl::ast::Track,
    has_musical_events: bool,
) -> bool {
    lane.instrument.is_midi_only()
        || (!has_musical_events && lane.preset.is_none() && owner.audio_clips().next().is_some())
}

enum SeekTarget {
    Position(u64),
    LoopStart(LoopRegion),
}

struct RenderState {
    project: Option<Project>,
    worker_report: Option<Arc<Mutex<WorkerReport>>>,
    worker_options: oc_engine::render_parallel::RenderWorkerOptions,
    /// Directory the loaded project's relative media paths resolve against.
    root: Option<PathBuf>,
    /// Preroll destination; discarded chunks reconstruct voices and DSP history.
    seek_target: Option<u64>,
    /// Wall-clock deadline for ordinary preroll while the transport plays.
    preroll_deadline: Option<std::time::Instant>,
    /// How long a playing seek may reconstruct the gap; [`SEEK_PREROLL_BUDGET`].
    preroll_budget: std::time::Duration,
    exact_seek: Option<seek_history::ExactSeek>,
    seek_trace_seq: Option<u64>,
    /// A lane has advanced across a gap without running its DSP.
    history_gaps: Vec<bool>,
    history_graph_gap: bool,
    seek_controls: Vec<loop_chase::SeekControls>,
    sustain_history: Vec<loop_chase::SustainHistory>,
    loop_chase: Option<loop_chase::LoopChase>,
    loop_replay: Option<loop_chase::ReplayCursor>,
    joining_lane: Option<loop_chase::JoiningLane>,
    /// Warm-up staging: pre-render into `rendered_ahead` while playback is idle.
    warm_fill: bool,
    /// Independent pattern/track instrument instances; the SoundFont player is one adapter.
    renderers: Vec<SmartSource>,
    /// The instrument spec each lane was built from, one per renderer.
    source_specs: Vec<LaneSpec>,
    /// Audio clips preloaded at project load; chunk mixing copies from here.
    clip_lanes: ClipLanes,
    /// Media version each loaded clip is pinned to, for reload logging.
    clip_media: Vec<(String, MediaKey)>,
    source_tracks: Vec<usize>,
    /// Preallocated main/aux buffers per source lane, planned at load.
    source_outputs: Vec<SourceOutput>,
    track_chunks: Vec<Vec<f32>>,
    /// Per-lane rendered audio, auxiliary pairs, errors and last block cost.
    lane_buffers: Vec<Vec<f32>>,
    lane_aux: Vec<Vec<Vec<f32>>>,
    lane_errors: Vec<Option<String>>,
    lane_costs: Vec<u64>,
    /// Lanes in the order the next block dispatches them.
    lane_order: Vec<usize>,
    /// Lanes, clips and returns by track for a block the graph schedules.
    track_sources: lane_render::TrackSources,
    /// First clip failure of each track in a scheduled block.
    clip_errors: Vec<Option<String>>,
    /// Persistent workers for lanes and graph chains; none renders serially.
    block_workers: Option<oc_engine::block_workers::BlockWorkers>,
    dsp_block: Vec<f32>,
    preroll_buffer: Vec<f32>,
    free_meter_frames: Vec<crate::meters::MeterFrame>,
    /// Per-chunk auxiliary returns keyed by (hosting track, stereo pair).
    aux_buffers: HashMap<(usize, usize), Vec<f32>>,
    /// Per-lane, per-pair PDC delay for auxiliary returns; sized at load.
    aux_delays: Vec<Vec<StereoDelayCompensator>>,
    /// Auxiliary sends already reported as unsupported, so each warns once.
    warned_aux: HashSet<(usize, usize)>,
    /// Tracks already reported to route an output port the source lacks.
    warned_ports: HashSet<usize>,
    /// Signature of everything an instrument or lane is built from. A project
    /// change that leaves it alone reuses the built sources instead of
    /// instantiating every plugin again.
    source_signature: Option<Vec<u8>>,
    preview_timing: Option<track_preview::PreviewTiming>,
    /// Only the editor's arrangement worker receives complete authored projects.
    score_scope: SoundFontScoreScope,
    dsp_pristine: bool,
    source_chains: Vec<oc_engine::graph::EffectChain>,
    source_delays: Vec<StereoDelayCompensator>,
    /// All MIDI events sorted by time
    events: Vec<MidiEvent>,
    /// Events split by track index
    events_by_track: Vec<Vec<usize>>, // indices into `events`
    /// Per-track event cursor (how far we've sent events)
    track_event_cursors: Vec<usize>,
    /// Notes each lane is holding, one bit per (channel, note) pair. A seek
    /// that skips audio releases these: the skipped range never names a note
    /// that started before the cursor, and channel state cannot stop it.
    sounding: Vec<u64>,
    performance_events: Vec<Vec<oc_synth::performance::ScheduledCommand>>,
    performance_cursors: Vec<usize>,
    /// Audio graph for mixing (owns effect chains)
    graph: Option<AudioGraph>,
    transport: Option<PluginTransport>,
    /// Current render position in frames
    render_cursor: u64,
    /// DSP always advances in unchanged blocks, even when the consumer seeks
    /// inside one. Retain its unconsumed suffix instead of repartitioning DSP.
    dsp_cursor: u64,
    rendered_ahead: std::collections::VecDeque<f32>,
    /// Total project duration in frames
    total_frames: u64,
    drain_frames: u64,
    /// Playback end for the current run; a preview stops at its content bound.
    play_end_frame: Option<u64>,
    /// Is rendering active
    playing: bool,
    paused: bool,
    /// True while the warm-up has published audio into the ring for the current
    /// seek generation, so a press can start the consumer instead of rendering.
    ring_prefilled: bool,
    /// Frames of the loop seam's fade-in still to apply, or 0. Set by the wrap,
    /// spent on the first chunk the pass after it renders.
    loop_seam_fade: u32,
    /// Actual origin of stopped warm audio, independent of the UI cursor.
    warm_ring_start_frame: u64,
    /// Sample rate
    sample_rate: u32,
    /// Number of tracks
    num_tracks: usize,
    /// Soundfont path (for creating renderers)
    soundfont_path: PathBuf,
    render_error: Option<String>,
    processing_fault: bool,
    waiting_for_clip: bool,
    /// Meters shared with the UI; None in offline-only test states.
    meter_hub: Option<Arc<MeterHub>>,
    /// Reused per-chunk input peaks so publishing does not allocate.
    meter_input_peaks: Vec<f32>,
    /// Instrument-construction counter; shared with the playback handle.
    instrument_instantiations: Arc<AtomicU64>,
    /// Live master-path latency; shared with the playback handle.
    chain_latency_frames: Arc<AtomicU64>,
    /// Held notes across every lane, published after each chunk (tests).
    #[cfg(test)]
    sounding_voices: Arc<AtomicU64>,
    /// Beat clock for the click; rebuilt whenever the project is loaded.
    clock: Option<ProjectClock>,
    click: ClickTrack,
    click_events: Vec<ClickEvent>,
    completed_count_in: Option<CountInState>,
    click_settings: ClickSettings,
    /// Count-in audio still to be emitted before the timeline starts.
    count_in: Option<CountInState>,
    /// Count-in armed for the next fresh Play. A running transport can render
    /// the count-in before the Play is applied, so the Play restarts it from
    /// this plan instead of trusting what `count_in` already emitted.
    armed_count_in: Option<CountInPlan>,
    /// Meter frames rendered ahead of the device, with the cursor frame that
    /// makes them audible.
    pending_meters: std::collections::VecDeque<PendingMeters>,
    /// Analyser node requested by the UI; survives project reloads.
    spectrum_target: Option<oc_engine::spectrum::SpectrumTarget>,
    /// Tracks handed to the source worker and not spliced in yet.
    pending_sources: Vec<usize>,
    /// Bumped on every project load; stale worker results are discarded.
    source_epoch: u64,
    /// Lanes a load left to build in the background, if any are left.
    deferred: Option<deferred_lanes::DeferredLanes>,
    /// Whether a progressive load may defer lanes. Only the render worker,
    /// which runs the background loader, sets it.
    defer_lanes: bool,
    /// Identifies the latest set of deferred lanes; bumped per build.
    lane_generation: u64,
    /// Per-track latency the mixer's delay compensation was built with.
    track_latency_plan: Vec<u32>,
    /// The last block waited for a deferred lane to load.
    waiting_for_sources: bool,
    /// Latencies deferred lanes reported, kept across this worker's loads.
    lane_latencies: Arc<deferred_lanes::LaneLatencies>,
    /// Live touch overrides; `None` in offline-only states and offline renders.
    touch: Option<Arc<oc_engine::touch::TouchRegistry>>,
    midi_cc: Option<Arc<MidiControlInput>>,
    preset_macros: Option<Arc<PresetMacroInput>>,
    /// Fold the monitored master to mono; read from the meter hub each loop.
    mono_check: bool,
    /// Short-term loudness of the monitored master.
    loudness: oc_engine::analysis::ShortTermLoudness,
    /// Left/right correlation of the monitored master, before any mono fold.
    correlation: Correlation,
}

/// A parked definition already owns the decoded PCM. Loading from its path
/// again would both duplicate work and race replacement of the file.
enum ClipLoad {
    Immediate,
    Progressive(u64),
    Prepared(Box<ClipLanes>),
}

impl RenderState {
    fn new(sample_rate: u32) -> Self {
        Self {
            project: None,
            worker_report: None,
            worker_options: oc_engine::render_parallel::RenderWorkerOptions::machine(),
            root: None,
            seek_target: None,
            preroll_deadline: None,
            preroll_budget: SEEK_PREROLL_BUDGET,
            exact_seek: None,
            seek_trace_seq: None,
            history_gaps: Vec::new(),
            history_graph_gap: false,
            seek_controls: Vec::new(),
            sustain_history: Vec::new(),
            loop_chase: None,
            loop_replay: None,
            joining_lane: None,
            warm_fill: false,
            renderers: Vec::new(),
            source_specs: Vec::new(),
            clip_lanes: ClipLanes::default(),
            clip_media: Vec::new(),
            source_tracks: Vec::new(),
            source_outputs: Vec::new(),
            track_chunks: Vec::new(),
            lane_buffers: Vec::new(),
            lane_aux: Vec::new(),
            lane_errors: Vec::new(),
            lane_costs: Vec::new(),
            lane_order: Vec::new(),
            track_sources: lane_render::TrackSources::default(),
            clip_errors: Vec::new(),
            block_workers: None,
            dsp_block: Vec::with_capacity(CHUNK_FRAMES * 2),
            preroll_buffer: Vec::with_capacity(CHUNK_FRAMES * 2),
            free_meter_frames: Vec::with_capacity(max_pending_meters(sample_rate)),
            aux_buffers: HashMap::new(),
            aux_delays: Vec::new(),
            warned_aux: HashSet::new(),
            warned_ports: HashSet::new(),
            source_signature: None,
            preview_timing: None,
            score_scope: SoundFontScoreScope::Open,
            dsp_pristine: true,
            source_chains: Vec::new(),
            source_delays: Vec::new(),
            events: Vec::new(),
            events_by_track: Vec::new(),
            track_event_cursors: Vec::new(),
            sounding: Vec::new(),
            performance_events: Vec::new(),
            performance_cursors: Vec::new(),
            graph: None,
            transport: None,
            render_cursor: 0,
            dsp_cursor: 0,
            rendered_ahead: std::collections::VecDeque::with_capacity(
                (lookahead_frames(sample_rate) + CHUNK_FRAMES) * 2,
            ),
            total_frames: 0,
            drain_frames: 0,
            play_end_frame: None,
            playing: false,
            paused: false,
            ring_prefilled: false,
            loop_seam_fade: 0,
            warm_ring_start_frame: 0,
            sample_rate,
            num_tracks: 0,
            soundfont_path: PathBuf::new(),
            render_error: None,
            processing_fault: false,
            waiting_for_clip: false,
            meter_hub: None,
            meter_input_peaks: Vec::new(),
            instrument_instantiations: Arc::new(AtomicU64::new(0)),
            chain_latency_frames: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            sounding_voices: Arc::new(AtomicU64::new(0)),
            clock: None,
            click: {
                let mut click = ClickTrack::new();
                click
                    .prepare(CHUNK_FRAMES * 2 + (sample_rate as usize * 3 / 100) * 2)
                    .expect("bounded click capacity");
                click
            },
            click_events: Vec::with_capacity(CHUNK_FRAMES * 2),
            completed_count_in: None,
            click_settings: ClickSettings::default(),
            count_in: None,
            armed_count_in: None,
            pending_meters: std::collections::VecDeque::with_capacity(max_pending_meters(
                sample_rate,
            )),
            spectrum_target: None,
            pending_sources: Vec::new(),
            source_epoch: 0,
            deferred: None,
            defer_lanes: false,
            lane_generation: 0,
            track_latency_plan: Vec::new(),
            waiting_for_sources: false,
            lane_latencies: Arc::default(),
            touch: None,
            midi_cc: None,
            preset_macros: None,
            mono_check: false,
            loudness: oc_engine::analysis::ShortTermLoudness::new(sample_rate),
            correlation: Correlation::new(sample_rate),
        }
    }

    /// End of the current playback run: a preview bound, else the whole project.
    fn timeline_end(&self) -> u64 {
        self.play_end_frame.unwrap_or(self.total_frames)
    }

    fn playback_end(&self) -> u64 {
        self.play_end_frame
            .unwrap_or_else(|| self.total_frames.saturating_add(self.drain_frames))
    }

    fn update_drain_frames(&mut self) {
        let Some(graph) = self.graph.as_ref() else {
            self.drain_frames = 0;
            return;
        };
        let mut source_tails = vec![0; self.num_tracks];
        for (&track, chain) in self.source_tracks.iter().zip(&self.source_chains) {
            source_tails[track] = source_tails[track].max(chain.tail_samples());
        }
        let effect_tail = u64::from(graph.max_effect_tail_with_sources(&source_tails)).min(
            u64::from(self.sample_rate)
                * u64::from(oc_engine::render_cache::MAX_DECLARED_PLUGIN_TAIL_SECONDS),
        );
        self.drain_frames = u64::from(graph.pre_master_latency_samples())
            + u64::from(graph.master_chain.latency_samples())
            + effect_tail;
    }

    fn extend_instrument_horizon(&mut self) -> Result<(), String> {
        use oc_engine::render_cache::{SourceHorizon, bounded_tail_samples, render_horizon};
        let (ends, tails): (Vec<_>, Vec<_>) = self
            .renderers
            .iter()
            .enumerate()
            .filter(|(lane, _)| self.preview_keeps_lane(*lane))
            .map(|(lane, source)| {
                let score_end = self.events_by_track[lane]
                    .last()
                    .map_or(0, |&index| self.events[index].time_samples);
                let performance_end = self.performance_events[lane]
                    .last()
                    .map_or(0, |event| event.sample);
                let tail = bounded_tail_samples(source.declared_tail_samples(), self.sample_rate);
                (score_end.max(performance_end), tail)
            })
            .unzip();
        self.total_frames = render_horizon(SourceHorizon {
            ends: &ends,
            tails: &tails,
            audio_end: 0,
            fallback_tail: 0,
            minimum_end: self.total_frames,
        })?;
        Ok(())
    }

    fn publish_ends(&self, playback: &StreamingPlayback) {
        playback
            .output_end_frames
            .store(self.playback_end(), Ordering::Release);
        playback
            .total_frames
            .store(self.timeline_end(), Ordering::Release);
    }

    /// These bindings belong to the worker and outlive any one graph.
    fn bind_worker_controls(&mut self, playback: &StreamingPlayback) {
        self.worker_report = Some(Arc::clone(&playback.worker_report));
        self.touch = Some(Arc::clone(&playback.touch));
        self.midi_cc.clone_from(&playback.midi_cc);
        self.preset_macros.clone_from(&playback.preset_macros);
        #[cfg(test)]
        {
            self.sounding_voices = Arc::clone(&playback.sounding_voices);
            self.publish_sounding_voices();
        }
    }

    /// Load a project, resolving its relative media paths against `root`.
    ///
    /// The directory travels with the load so the first load after opening a
    /// file never depends on the panel having stored the open path yet.
    fn load_project_from(
        &mut self,
        project: Cow<'_, Project>,
        soundfont_path: PathBuf,
        root: Option<PathBuf>,
        cursor: u64,
    ) -> Result<(), String> {
        if self.can_restore_prepared_arrangement(&project, &soundfont_path, root.as_deref()) {
            self.install_prepared_mix(project, None, cursor);
            return Ok(());
        }
        let previous_root = std::mem::replace(&mut self.root, root);
        let result =
            self.replace_project(project, soundfont_path, ClipLoad::Progressive(cursor), None);
        if result.is_err() {
            self.root = previous_root;
        }
        result
    }

    fn load_project(&mut self, project: &Project, soundfont_path: PathBuf) -> Result<(), String> {
        self.replace_project(
            Cow::Borrowed(project),
            soundfont_path,
            ClipLoad::Immediate,
            None,
        )
    }

    /// Rebuild internal state from a new project.
    fn replace_project(
        &mut self,
        project: Cow<'_, Project>,
        soundfont_path: PathBuf,
        clips: ClipLoad,
        preview_timing: Option<track_preview::PreviewTiming>,
    ) -> Result<(), String> {
        // Build a replacement completely before publishing it. No partial track
        // set or bypassed effect chain may be reported as a loaded project.
        let clock = ProjectClock::new(&project.properties)?;
        let mut replacement = Self::new(self.sample_rate);
        replacement.preview_timing = preview_timing;
        replacement.score_scope = self.score_scope;
        let mut reuse = source_reuse::SourceReuse::Fresh;
        replacement.source_epoch = self.source_epoch.wrapping_add(1);
        replacement.worker_report.clone_from(&self.worker_report);
        replacement.lane_generation = self.lane_generation.wrapping_add(1);
        replacement.defer_lanes = self.defer_lanes;
        replacement.lane_latencies = Arc::clone(&self.lane_latencies);
        replacement.root.clone_from(&self.root);
        replacement.meter_hub = self.meter_hub.take();
        replacement.block_workers = self.block_workers.take();
        replacement.meter_input_peaks = std::mem::take(&mut self.meter_input_peaks);
        replacement.instrument_instantiations = Arc::clone(&self.instrument_instantiations);
        replacement.chain_latency_frames = Arc::clone(&self.chain_latency_frames);
        #[cfg(test)]
        {
            replacement.sounding_voices = Arc::clone(&self.sounding_voices);
        }
        replacement.touch.clone_from(&self.touch);
        replacement.midi_cc.clone_from(&self.midi_cc);
        replacement.preset_macros.clone_from(&self.preset_macros);
        replacement.click_settings = self.click_settings;
        replacement.preroll_budget = self.preroll_budget;
        replacement.clock = Some(clock);
        replacement.mono_check = self.mono_check;
        replacement
            .spectrum_target
            .clone_from(&self.spectrum_target);
        let chain_latency = self.chain_latency_frames.load(Ordering::Acquire);
        if let Err(error) =
            replacement.build_project(&project, soundfont_path, clips, self, &mut reuse)
        {
            self.meter_hub = replacement.meter_hub.take();
            self.block_workers = replacement.block_workers.take();
            self.meter_input_peaks = std::mem::take(&mut replacement.meter_input_peaks);
            reuse.rollback(&mut replacement, self);
            self.chain_latency_frames
                .store(chain_latency, Ordering::Release);
            return Err(error);
        }
        reuse.restart(&mut replacement);
        replacement.project = Some(project.into_owned());
        // Streamed clips stay pinned to the decode they were loaded with; this
        // line is the only place a changed source file becomes visible.
        for (name, media) in &replacement.clip_media {
            if self
                .clip_media
                .iter()
                .any(|(previous_name, previous)| previous_name == name && previous != media)
            {
                log::info!(
                    "[render_thread] audio clip '{name}' media changed; reloading its decode"
                );
            }
        }
        *self = replacement;
        Ok(())
    }

    fn build_project(
        &mut self,
        project: &Project,
        soundfont_path: PathBuf,
        clips: ClipLoad,
        previous: &mut Self,
        reuse: &mut source_reuse::SourceReuse,
    ) -> Result<(), String> {
        // A full rebuild instantiates every instrument, so name the work as it
        // runs: the panel has nothing else to show for a multi-second load.
        // The scope publishes progress only while this build owns the report.
        let progress = crate::build_progress::scope(project.tracks.len());
        if let Some(report) = &self.worker_report {
            report.lock().unwrap().begin_build(progress.generation());
        }
        #[cfg(test)]
        let phase = std::time::Instant::now();
        let worker_options = if matches!(clips, ClipLoad::Prepared(_)) {
            // Speculation runs a single bounded producer, even on large hosts.
            oc_engine::render_parallel::RenderWorkerOptions::new(std::num::NonZeroUsize::MIN)
        } else {
            crate::gui_settings::load().worker_options()
        };
        self.worker_options = worker_options;
        let preset_definitions = &project.presets;
        let resolved = oc_dsl::preset::resolve_cow(project)?;
        let project = resolved.as_ref();
        // A pattern's preset overrides its host track's preset for its clips.
        // Refuse a reference the project does not declare instead of streaming
        // the track's instrument as a silent fallback.
        oc_engine::source_lanes::validate(project)?;
        #[cfg(test)]
        crate::profile_phase("build_resolve", phase);
        #[cfg(test)]
        let phase = std::time::Instant::now();
        if let Some(error) = oc_host::plugin_preset_render_error(project) {
            return Err(error);
        }
        #[cfg(test)]
        crate::profile_phase("build_plugin_check", phase);
        #[cfg(test)]
        let phase = std::time::Instant::now();
        if self.sample_rate == 0 {
            return Err("Streaming sample rate must be positive".into());
        }
        self.transport = Some(PluginTransport::from_project(
            0,
            self.sample_rate,
            &project.properties,
        )?);
        self.soundfont_path = soundfont_path;
        self.num_tracks = project.tracks.len();

        // Interpret project → MIDI events
        let settings = InterpretSettings {
            sample_rate: self.sample_rate,
            ..Default::default()
        };
        let (mut source_project, mut source_tracks) = split_source_lanes(project)?;
        progress.stage(crate::build_progress::Stage::Arrangement);
        // Preserve the original duration even if muted, unreferenced sources are
        // omitted. Sidechain taps still need their source audio despite mute.
        if project
            .tracks
            .iter()
            .any(|track| track.performance.is_some())
        {
            oc_dsl::validate(project)
                .map_err(|errors| format!("Invalid performance project: {errors:?}"))?;
        }
        let full_performance_end = source_project
            .tracks
            .iter()
            .filter_map(|track| track.performance.as_ref())
            .map(|timeline| {
                oc_synth::performance::schedule(
                    timeline,
                    &ProjectClock::new(&project.properties)?,
                    self.sample_rate,
                )
            })
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .flatten()
            .map(|event| event.sample)
            .max()
            .unwrap_or(0);
        let keep = self.preview_timing.as_ref().map_or_else(
            || track_preview::source_selection_for(project),
            track_preview::PreviewTiming::track_mask,
        );
        let keep_source = |target: usize| keep[target];
        let mut pruned_score_end = 0;
        if source_tracks.iter().any(|&target| !keep_source(target)) {
            // Only a pruned project needs a second score to preserve the end
            // of muted lanes. Interpret the complete score before reindexing.
            let score_project = score_without_performance(&source_project);
            pruned_score_end = interpret::try_interpret(score_project.as_ref(), &settings)?
                .last()
                .map_or(0, |event| event.time_samples);
            let retained: Vec<_> = source_project
                .tracks
                .into_iter()
                .zip(source_tracks)
                .filter(|(_, target)| keep_source(*target))
                .collect();
            (source_project.tracks, source_tracks) = retained.into_iter().unzip();
        }
        // Match offline source rendering: graph faders/pan/mutes must not also
        // become sampler CC7/CC10 or suppress source notes before graph mixing.
        for track in &mut source_project.tracks {
            track.mix.volume_db = 0.0;
            track.mix.pan = 0.0;
            track.mix.mute = false;
            track.mix.solo = false;
        }
        self.source_tracks = source_tracks;
        self.performance_events = Vec::with_capacity(source_project.tracks.len());
        for (lane, track) in source_project.tracks.iter().enumerate() {
            let commands = if let Some(timeline) = &track.performance {
                let delegated = oc_engine::performance_send::project_plan(
                    project,
                    self.source_tracks[lane],
                    self.sample_rate,
                )?;
                oc_synth::performance::schedule(
                    timeline,
                    &ProjectClock::new(&project.properties)?,
                    self.sample_rate,
                )?
                .into_iter()
                .filter(|command| {
                    !matches!(command.message,
                        oc_dsl::performance::ChannelCommand::ControlChange { controller, .. }
                        if delegated.iter().any(|(cc, _, _)| *cc == controller))
                })
                .collect()
            } else {
                Vec::new()
            };
            self.performance_events.push(commands);
        }
        self.performance_cursors = vec![0; source_project.tracks.len()];
        self.events = interpret::try_interpret(
            score_without_performance(&source_project).as_ref(),
            &settings,
        )?;
        self.events.retain(|event| {
            source_project.tracks[event.track_index]
                .performance
                .is_none()
        });
        // Calculate total duration
        let last_event = self
            .events
            .last()
            .map_or(0, |event| event.time_samples)
            .max(pruned_score_end)
            .max(full_performance_end);
        let clip_end = oc_engine::audio_clip::project_end_frame(project, self.sample_rate)?;
        let tail = self.sample_rate as u64 * 2;
        let declared_frames = if !project.sections.is_empty() {
            // Keep the desktop section budget and its existing frame rounding.
            (crate::project_extent::section_seconds(project)? * f64::from(self.sample_rate)).ceil()
                as u64
        } else {
            // A preview can hand this prepared graph back to the arrangement.
            // Only play_end_frame limits an audition, never the graph length.
            oc_dsl::arrangement::playback_floor_sample(project, self.sample_rate)?
        };
        self.total_frames = (last_event.max(clip_end) + tail)
            .max(self.sample_rate as u64)
            .max(declared_frames);

        let immediate = matches!(clips, ClipLoad::Immediate);
        let progressive_cursor = match clips {
            ClipLoad::Immediate => None,
            ClipLoad::Prepared(lanes) => {
                self.clip_lanes = *lanes;
                self.clip_media = self.clip_lanes.identities();
                None
            }
            ClipLoad::Progressive(cursor) => {
                self.clip_lanes = ClipLanes::load_progressively_for_tracks(
                    project,
                    self.sample_rate,
                    self.root.as_deref(),
                    cursor,
                    self.preview_timing
                        .as_ref()
                        .map(track_preview::PreviewTiming::track_mask),
                )?;
                self.clip_media = self.clip_lanes.identities();
                Some(cursor)
            }
        };

        // Split events by track (store indices for efficiency)
        self.events_by_track = vec![Vec::new(); source_project.tracks.len()];
        for (idx, event) in self.events.iter().enumerate() {
            if event.track_index < source_project.tracks.len() {
                self.events_by_track[event.track_index].push(idx);
            }
        }

        // Reset cursors
        self.track_event_cursors = vec![0; source_project.tracks.len()];
        let silent_lanes: Vec<_> = source_project
            .tracks
            .iter()
            .enumerate()
            .map(|(lane, track)| {
                let has_musical = track.performance.is_some()
                    || self.events_by_track[lane]
                        .iter()
                        .any(|&index| is_musical_event(&self.events[index].event));
                clip_only_lane(
                    &project.tracks[self.source_tracks[lane]],
                    track,
                    has_musical,
                )
            })
            .collect();
        *reuse = self.plan_source_reuse(project, &source_project, &silent_lanes, previous);
        // A progressive load builds the instruments the cursor needs now and
        // leaves the rest to the background loader.
        let defer_from = progressive_cursor.filter(|_| self.defer_lanes);
        let defer_window =
            (deferred_lanes::DEFERRED_LANE_WINDOW_SECONDS * f64::from(self.sample_rate)) as u64;
        #[cfg(test)]
        crate::profile_phase("build_split_interpret", phase);
        #[cfg(test)]
        let phase = std::time::Instant::now();

        // The bar weighs hosted plugins by what they cost to prepare; the mixer
        // carries only each track's own effects (see the graph build below).
        let effect_units = oc_engine::graph::GraphProject::streaming(project).hosted_effect_count()
            * crate::build_progress::HOSTED_EFFECT_UNITS;
        let mut lane_units_done = 0;

        // Recreate for each project version: changed SoundFonts and residual
        // voices/controllers must not leak across edits with equal track counts.
        if !matches!(reuse, source_reuse::SourceReuse::All) {
            // A reused lane set that no longer matches the pruned track list is
            // rebuilt from scratch: its chains and specs must go with it.
            self.renderers.clear();
            self.source_chains.clear();
            self.source_specs.clear();
            let mut presets_by_name = HashMap::with_capacity(project.presets.len());
            for preset in &project.presets {
                presets_by_name
                    .entry(preset.name.as_str())
                    .or_insert(preset);
            }
            let lane_presets: Vec<_> = source_project
                .tracks
                .iter()
                .map(|track| {
                    track
                        .preset
                        .as_deref()
                        .and_then(|name| presets_by_name.get(name).copied())
                })
                .collect();
            let mut find_staging_lane =
                oc_engine::loudness::streaming_sf3_overlap_available(worker_options);
            let mut preceding_trim = false;
            let mut staging_lane = None;
            let calibration_presets: Vec<_> = source_project
                .tracks
                .iter()
                .zip(&lane_presets)
                .enumerate()
                .filter_map(|(lane, (track, preset))| {
                    if reuse.keeps_dormant(lane) {
                        return None;
                    }
                    // The first active SoundFont is the only one we can move
                    // ahead without changing the shared bank access order.
                    if find_staging_lane
                        && !silent_lanes[lane]
                        && oc_engine::soundfont::is_streaming_source(*preset)
                    {
                        find_staging_lane = false;
                        if preceding_trim
                            && lane_build::can_stage_sf3(track, *preset, &self.soundfont_path)
                        {
                            staging_lane = Some(lane);
                        }
                    }
                    let pinned = track
                        .engine_params
                        .iter()
                        .flatten()
                        .any(|(key, _)| key == oc_engine::loudness::TRIM_PARAM);
                    let preset = preset.filter(|_| !pinned)?;
                    if find_staging_lane && !preceding_trim && !silent_lanes[lane] {
                        preceding_trim = oc_engine::loudness::can_prepare_in_parallel(preset);
                    }
                    Some(preset)
                })
                .collect();
            let mut deferred_spans = None;
            let later: Vec<_> = source_project
                .tracks
                .iter()
                .zip(&lane_presets)
                .enumerate()
                .map(|(lane, (track, preset))| {
                    let Some(cursor) = defer_from.filter(|_| {
                        !reuse.keeps_dormant(lane)
                            && !silent_lanes[lane]
                            && track.performance.is_none()
                            && oc_engine::block_source::hosts_plugin(*preset)
                    }) else {
                        return false;
                    };
                    let spans = lane_note_spans(&self.events, &self.events_by_track[lane]);
                    let later = spans
                        .distance(cursor, None)
                        .is_none_or(|distance| distance >= defer_window);
                    if later {
                        let deferred_spans = deferred_spans.get_or_insert_with(|| {
                            vec![deferred_lanes::NoteSpans::default(); lane_presets.len()]
                        });
                        deferred_spans[lane] = spans;
                    }
                    later
                })
                .collect();
            // Only a deferred lane hands owned build inputs to another thread.
            let mut deferred = deferred_spans.map(|spans| {
                deferred_lanes::DeferredLanes::new(
                    self.lane_generation,
                    Arc::new(project.clone()),
                    Arc::new(preset_definitions.clone()),
                    Arc::new(source_project.tracks.clone()),
                    spans,
                )
            });
            let lane_units: usize = lane_presets
                .iter()
                .map(|preset| {
                    crate::build_progress::lane_units(oc_engine::block_source::hosts_plugin(
                        *preset,
                    ))
                })
                .sum();
            progress.plan(source_project.tracks.len(), lane_units + effect_units);
            std::thread::scope(|scope| -> Result<(), String> {
                let staging_lane = if let Some(lane) = staging_lane.filter(|&lane| !later[lane]) {
                    let warmup = oc_engine::loudness::NativeTrimWarmup::new(
                        calibration_presets,
                        worker_options,
                    );
                    let overlap = warmup.can_overlap();
                    scope.spawn(move || warmup.prepare());
                    overlap.then_some(lane)
                } else {
                    scope.spawn(move || {
                        oc_engine::loudness::prepare_parallel_with_options(
                            calibration_presets,
                            worker_options,
                        )
                    });
                    None
                };
                let mut assets = oc_engine::block_source::StreamingSourceAssets::default();
                let mut staged = None;
                let staging = staging_lane.into_iter().map(|lane| (lane, true));
                let ordered = (0..lane_presets.len()).map(|lane| (lane, false));
                for (lane_index, staging_source) in staging.chain(ordered) {
                    let track = &source_project.tracks[lane_index];
                    let preset = lane_presets[lane_index];
                    if !staging_source {
                        progress.lane(lane_index, &track.name);
                    }
                    if reuse.keeps_dormant(lane_index) {
                        self.renderers.push(SmartSource::new(
                            BlockSource::Silent,
                            self.sample_rate,
                            track.mix.smart_disable,
                        ));
                        self.source_chains
                            .push(oc_engine::graph::EffectChain::new());
                        self.source_specs
                            .push(previous.source_specs[lane_index].clone());
                        continue;
                    }
                    if later[lane_index] {
                        // A silent stand-in holds the lane's place; rendering
                        // waits for the real instrument before its first note.
                        let key = deferred_lanes::latency_key(preset, track, self.sample_rate);
                        deferred.as_mut().expect("deferred lane plan").defer(
                            lane_index,
                            key,
                            self.lane_latencies.reserve(key, self.sample_rate),
                        );
                        self.source_chains
                            .push(oc_engine::graph::EffectChain::new());
                        self.source_specs.push(LaneSpec {
                            preset: preset.cloned(),
                            params: Vec::new(),
                            performance: false,
                            smart_disable: track.mix.smart_disable,
                        });
                        self.renderers.push(SmartSource::new(
                            BlockSource::Silent,
                            self.sample_rate,
                            track.mix.smart_disable,
                        ));
                        continue;
                    }
                    #[cfg(test)]
                    let source_start = std::time::Instant::now();
                    let prepared = if Some(lane_index) == staging_lane && !staging_source {
                        staged.take()
                    } else {
                        None
                    };
                    #[cfg(test)]
                    let report_source = prepared.is_none();
                    let events = if prepared.is_none() {
                        self.events_by_track[lane_index]
                            .iter()
                            .map(|&index| &self.events[index].event)
                            .collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    };
                    let input = lane_build::LaneInput {
                        assets: &mut assets,
                        project,
                        preset_definitions,
                        track,
                        preset,
                        soundfont_path: &self.soundfont_path,
                        sample_rate: self.sample_rate,
                        root: self.root.as_deref(),
                        events: &events,
                        silent: silent_lanes[lane_index],
                        score_scope: if prepared.is_none()
                            && self.score_scope == SoundFontScoreScope::Fixed
                            && self.preview_timing.is_none()
                            && track.performance.is_none()
                            && oc_engine::soundfont::is_streaming_source(preset)
                            && lane_build::setup_is_at_origin(
                                self.events_by_track[lane_index]
                                    .iter()
                                    .map(|&index| &self.events[index]),
                            ) {
                            SoundFontScoreScope::Fixed
                        } else {
                            SoundFontScoreScope::Open
                        },
                        performance: track
                            .performance
                            .is_some()
                            .then_some(self.performance_events[lane_index].as_slice()),
                        workers: worker_options,
                        instantiations: &self.instrument_instantiations,
                    };
                    if staging_source {
                        staged = Some(lane_build::prepare_instrument(input));
                    } else {
                        let lane = lane_build::build_lane_with_instrument(input, prepared)?;
                        self.source_chains.push(lane.chain);
                        self.source_specs.push(lane.spec);
                        self.renderers.push(lane.source);
                        lane_units_done += crate::build_progress::lane_units(
                            oc_engine::block_source::hosts_plugin(preset),
                        );
                        progress.advance(lane_units_done);
                    }
                    #[cfg(test)]
                    if report_source && std::env::var_os("OCP_STREAM_PROFILE").is_some() {
                        eprintln!(
                            "source_load track={} milliseconds={:.3}",
                            track.name,
                            source_start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                }
                Ok(())
            })?;
            self.deferred = deferred;
        } else {
            let pending = self.deferred.as_ref().map_or(0, |lanes| lanes.remaining());
            progress.plan(
                source_project.tracks.len(),
                effect_units + pending * crate::build_progress::HOSTED_INSTRUMENT_UNITS,
            );
        }

        reuse.swap_dormant(self, previous);
        self.extend_instrument_horizon()?;
        progress.stage(crate::build_progress::Stage::Effects);
        // Auxiliary pairs are planned once per load; blocks only reuse buffers.
        self.source_outputs
            .resize_with(self.renderers.len(), || SourceOutput::new(0, &[]));
        // A fresh load holds no voices, and the set is sized once so marking a
        // note while rendering never allocates.
        self.sounding = vec![0; self.renderers.len() * SOUNDING_WORDS];

        #[cfg(test)]
        crate::profile_phase("build_sources", phase);
        #[cfg(test)]
        let phase = std::time::Instant::now();
        self.build_mixer(
            project,
            progress.graph_report(lane_units_done, effect_units),
        )?;
        #[cfg(test)]
        crate::profile_phase("build_graph", phase);
        #[cfg(test)]
        let phase = std::time::Instant::now();

        if immediate {
            self.clip_lanes = ClipLanes::load(project, self.sample_rate, self.root.as_deref())?;
            self.clip_media = self.clip_lanes.identities();
        }
        #[cfg(test)]
        crate::profile_phase("build_graph_clips", phase);

        self.history_gaps = vec![false; self.renderers.len()];
        self.seek_controls = (0..self.renderers.len())
            .map(|lane| self.seek_controls_for_lane(lane))
            .collect();
        self.sustain_history = (0..self.renderers.len())
            .map(|lane| self.sustain_for_lane(lane))
            .collect();
        // NOTE: Do NOT pre-send events here. The render_chunk() method handles
        // all event dispatching naturally as it advances through the timeline.
        // Pre-sending causes double-dispatch and overflows the player's internal
        // event ringbuffer.

        // Build audio graph (effect chains, routing, buses, master)
        self.render_cursor = 0;
        self.dsp_cursor = 0;
        self.rendered_ahead.clear();
        if let Some(deferred) = &mut self.deferred {
            if matches!(reuse, source_reuse::SourceReuse::All) {
                // The existing plan keeps its generation and latency reservations,
                // but pending builds need the edited events and project.
                deferred.spans = self
                    .events_by_track
                    .iter()
                    .enumerate()
                    .map(|(lane, indices)| {
                        if deferred.is_pending(lane) {
                            lane_note_spans(&self.events, indices)
                        } else {
                            deferred_lanes::NoteSpans::default()
                        }
                    })
                    .collect();
                deferred.project = Arc::new(project.clone());
                deferred.tracks = Arc::new(source_project.tracks);
            }
            deferred.attach_progress(progress);
            self.publish_lane_progress();
        }
        Ok(())
    }

    fn prepare_source_chain(chain: &mut oc_engine::graph::EffectChain) -> Result<(), String> {
        chain
            .prepare_block(CHUNK_FRAMES)
            .map_err(|error| format!("Source chain preparation failed: {error:?}"))
    }

    fn plan_source_delays(&mut self, project: &Project) -> Result<(), String> {
        let mut track_latencies = self
            .preview_timing
            .as_ref()
            .map(track_preview::PreviewTiming::omitted_source_latencies)
            .unwrap_or_else(|| vec![0; self.num_tracks]);
        let source_latencies = (0..self.renderers.len())
            .map(|lane| self.lane_latency(lane))
            .collect::<Vec<_>>();
        for (&target, &latency) in self.source_tracks.iter().zip(&source_latencies) {
            track_latencies[target] = track_latencies[target].max(latency);
        }
        // A later admission must not release another lane's reservation
        // while it still has audio in flight.
        for (next, &reserved) in track_latencies.iter_mut().zip(&self.track_latency_plan) {
            *next = (*next).max(reserved);
        }
        self.source_delays
            .resize_with(source_latencies.len(), || StereoDelayCompensator::new(0));
        for ((delay, &target), latency) in self
            .source_delays
            .iter_mut()
            .zip(&self.source_tracks)
            .zip(source_latencies)
        {
            delay
                .try_set_frames(track_latencies[target] - latency)
                .map_err(|e| e.to_string())?;
        }
        self.track_latency_plan = track_latencies;
        self.sync_aux_plan(project)
    }

    fn build_mixer(
        &mut self,
        project: &Project,
        build_report: oc_engine::graph::GraphBuildReport,
    ) -> Result<(), String> {
        for chain in &mut self.source_chains {
            Self::prepare_source_chain(chain)?;
        }
        self.plan_source_delays(project)?;
        // Preset effects run on the pattern lanes; the graph's chains carry only
        // each track's own effects, exactly as an in-place chain patch does.
        self.graph = Some(AudioGraph::try_from_view_with_live_inputs(
            oc_engine::graph::GraphProject::streaming(project),
            self.sample_rate,
            &self.track_latency_plan,
            self.root.as_deref(),
            GraphLiveInputs {
                touch: self.touch.clone(),
                midi_cc: self.midi_cc.clone(),
                preset_macros: self.preset_macros.clone(),
                build_report: Some(build_report),
            },
        )?);
        if let Some(graph) = &mut self.graph {
            graph.set_spectrum_target(self.spectrum_target.clone());
        }
        self.prepare_mixer()
    }

    /// A source joins an existing track. Its mixer settings are already live.
    /// Keep insert instances, tails and automation cursors across the join.
    fn refresh_source_plan(&mut self, project: &Project) -> Result<(), String> {
        self.plan_source_delays(project)?;
        self.graph
            .as_mut()
            .ok_or("No mixer for incoming sources")?
            .finish_source_latencies(&self.track_latency_plan)
            .map_err(|error| error.to_string())?;
        self.prepare_mixer()
    }

    fn prepare_mixer(&mut self) -> Result<(), String> {
        self.prepare_streaming()?;
        if let Some(graph) = &self.graph {
            publish_chain_latency(&self.chain_latency_frames, graph);
        }
        self.update_drain_frames();
        self.meter_input_peaks.clear();
        self.meter_input_peaks.resize(self.num_tracks, 0.0);
        if let Some(hub) = &self.meter_hub {
            if let Some(graph) = self.graph.as_ref() {
                hub.set_layout(
                    graph.track_chains.len(),
                    graph.bus_names(),
                    oc_engine::graph::MASTER_CHANNELS,
                );
            }
            hub.set_available(true);
        }
        Ok(())
    }

    /// Latency of one lane as delay compensation sees it: what the built lane
    /// reports, or what the mixer reserved for a lane still loading.
    fn lane_latency(&self, lane: usize) -> u32 {
        if let Some(deferred) = &self.deferred
            && deferred.is_pending(lane)
        {
            return deferred.reserve[lane];
        }
        self.renderers[lane].latency_samples() + self.source_chains[lane].latency_samples()
    }

    fn processing_failed(&self) -> bool {
        self.renderers.iter().any(SmartSource::processing_failed)
            || self
                .source_chains
                .iter()
                .any(oc_engine::graph::EffectChain::processing_failed)
            || self
                .graph
                .as_ref()
                .is_some_and(AudioGraph::processing_failed)
    }

    fn take_processing_error(&mut self) -> Option<String> {
        use oc_audio::ProcessingFailureReport as Report;
        if !self.processing_fault {
            return None;
        }
        let mut report = Report::Unavailable;
        for source in &self.renderers {
            if source.processing_failed() {
                report = report.merge(source.take_processing_failure());
            }
            if matches!(report, Report::Ready(_)) {
                break;
            }
        }
        if !matches!(report, Report::Ready(_)) {
            for chain in &self.source_chains {
                if chain.processing_failed() {
                    report = report.merge(chain.take_processing_failure());
                }
                if matches!(report, Report::Ready(_)) {
                    break;
                }
            }
        }
        if !matches!(report, Report::Ready(_))
            && let Some(graph) = &self.graph
        {
            report = report.merge(graph.take_processing_failure());
        }
        let message = match report {
            Report::Pending => return None,
            Report::Ready(message) => message,
            Report::Reported => {
                "A plugin failed; its diagnostic was already reported by another owner".into()
            }
            Report::Unavailable => "An audio processor failed without a detailed diagnostic".into(),
        };
        self.processing_fault = false;
        Some(message)
    }

    fn prepare_streaming(&mut self) -> Result<(), String> {
        if let Some(graph) = &mut self.graph {
            graph
                .prepare(CHUNK_FRAMES)
                .map_err(|error| error.to_string())?;
            // Lanes join the graph's block schedule where it can order them.
            graph.set_block_sources(Some(&self.source_tracks));
        }
        self.track_chunks
            .resize_with(self.num_tracks, || Vec::with_capacity(CHUNK_FRAMES * 2));
        for buffer in &mut self.track_chunks {
            if buffer.capacity() < CHUNK_FRAMES * 2 {
                buffer.reserve(CHUNK_FRAMES * 2 - buffer.len());
            }
        }
        self.prepare_lane_buffers();
        self.prepare_meter_frames();
        Ok(())
    }

    fn clear_pending_meters(&mut self) {
        while let Some(pending) = self.pending_meters.pop_front() {
            self.free_meter_frames.push(pending.frame);
        }
    }

    fn prepare_meter_frames(&mut self) {
        self.clear_pending_meters();
        self.free_meter_frames.clear();
        if self.meter_hub.is_some()
            && let Some(graph) = &self.graph
        {
            for _ in 0..max_pending_meters(self.sample_rate) {
                self.free_meter_frames.push(MeterHub::capture(
                    graph,
                    &[],
                    &[],
                    &[],
                    MonitorValues::default(),
                ));
            }
        }
    }

    /// Point the analyser at a panel target (`track:N`, `bus:name`, `master`).
    fn set_spectrum_target(&mut self, target: Option<String>) {
        let resolved = target.and_then(|target| resolve_spectrum_target(&target));
        self.spectrum_target = resolved.clone();
        if let Some(graph) = &mut self.graph {
            graph.set_spectrum_target(resolved);
        }
    }

    /// Patch a mixer-only edit. Existing instruments are never rebuilt; a track
    /// that was muted (and pruned) at load is handed to the source worker.
    fn apply_mixer(
        &mut self,
        project: &Project,
        soundfont_path: PathBuf,
    ) -> Result<MixerOutcome, String> {
        if self.project.is_none() || self.graph.is_none() {
            self.load_project(project, soundfont_path)?;
            return Ok(MixerOutcome::Reloaded);
        }
        self.soundfont_path = soundfont_path;
        let authored = project;
        let resolved = oc_dsl::preset::resolve_cow(project)?;
        let project = resolved.as_ref();
        let audible = oc_engine::graph::audible_tracks(project);
        let missing: Vec<usize> = audible
            .iter()
            .enumerate()
            .filter(|(_, audible)| **audible)
            .map(|(index, _)| index)
            .filter(|index| !self.source_tracks.contains(index))
            .filter(|index| !self.pending_sources.contains(index))
            .collect();
        if let Some(graph) = self.graph.as_mut() {
            graph.apply_mixer_state(project);
            graph.apply_send_state(project);
            graph.set_master_gain_db(project.master.as_ref().map_or(0.0, |m| m.volume_db));
        }
        // A send added or retargeted by the mixer changes what lanes capture.
        let aux_result = self.sync_aux_plan(project);
        self.project = Some(resolved.into_owned());
        aux_result?;
        self.prepare_streaming()?;
        if missing.is_empty() {
            return Ok(MixerOutcome::Patched);
        }
        // Performance lanes need complete controller/held-note history. The
        // score-only hot-add worker cannot reconstruct that state by skipping
        // commands before the current frame. Rebuild and use bounded exact
        // history preroll instead of silently dropping those commands.
        if missing
            .iter()
            .any(|&index| authored.tracks[index].performance.is_some())
        {
            let end = self.play_end_frame;
            self.load_project(authored, self.soundfont_path.clone())?;
            self.play_end_frame = end;
            return Ok(MixerOutcome::Reloaded);
        }
        self.pending_sources.extend(missing.iter().copied());
        Ok(MixerOutcome::NeedsSources { tracks: missing })
    }

    /// Patch the effect chains an FX edit changed, without touching sources.
    ///
    /// A parameter change is faded into the live device, so the chain keeps its
    /// DSP state and the edit cannot click; a shape change rebuilds that one
    /// chain. An edit the chains cannot absorb (a track or bus came or went)
    /// reloads the project and keeps the transport where it was.
    fn apply_chain_change(
        &mut self,
        project: &Project,
        soundfont_path: PathBuf,
    ) -> Result<ChainOutcome, String> {
        if self.project.is_none() || self.graph.is_none() {
            self.load_project(project, soundfont_path)?;
            return Ok(ChainOutcome::Reloaded);
        }
        self.soundfont_path = soundfont_path.clone();
        let resolved = oc_dsl::preset::resolve_cow(project)?;
        let previous = self
            .project
            .as_ref()
            .ok_or_else(|| "No project loaded".to_string())?;
        // A running transport fades the change; a stopped one applies it at
        // once, so the next press renders the new value from its first sample.
        let fade = self.playing || self.paused;
        let patched = self.graph.as_mut().unwrap().patch_chains(
            previous,
            resolved.as_ref(),
            self.touch.as_ref(),
            fade,
        )?;
        let chains = match patched {
            oc_engine::graph::ChainPatch::Patched { chains } => chains as u64,
            oc_engine::graph::ChainPatch::Structural => {
                let end = self.play_end_frame;
                self.load_project(project, soundfont_path)?;
                self.play_end_frame = end;
                return Ok(ChainOutcome::Reloaded);
            }
        };
        self.project = Some(resolved.into_owned());
        self.prepare_streaming()?;
        Ok(ChainOutcome::Patched { chains })
    }

    /// Drop audio staged while the transport was stopped.
    ///
    /// A warm-up renders ahead of the playhead with the chains it was built
    /// from; once an edit changed a chain, that audio cannot be published by
    /// the next press.
    fn discard_staged_audio(&mut self, playback: &StreamingPlayback) {
        self.rendered_ahead.clear();
        self.ring_prefilled = false;
        self.warm_fill = false;
        invalidate_playback_buffer(playback);
    }

    /// Plan every lane's auxiliary pairs from the project's sends.
    ///
    /// A send the source cannot fan out keeps the main pair only and warns
    /// once per load; offline rendering rejects that project instead.
    fn sync_aux_plan(&mut self, project: &Project) -> Result<(), String> {
        if self.source_outputs.len() != self.renderers.len() {
            self.source_outputs
                .resize_with(self.renderers.len(), || SourceOutput::new(0, &[]));
        }
        let mut changed = self.aux_delays.len() != self.renderers.len();
        self.aux_delays.resize_with(self.renderers.len(), Vec::new);
        let requested = oc_engine::render_cache::aux_pairs_by_track(project);
        let mut plans = HashMap::new();
        let mut warned = std::mem::take(&mut self.warned_aux);
        let mut warned_ports = std::mem::take(&mut self.warned_ports);
        for lane in 0..self.renderers.len() {
            let track = self.source_tracks[lane];
            let pairs = requested.get(track).map(Vec::as_slice).unwrap_or(&[]);
            let name = project
                .tracks
                .get(track)
                .map_or("", |track| track.name.as_str());
            let plan = plans.entry(track).or_insert_with(|| {
                oc_engine::render_cache::TrackOutputPlan::new(project, track, self.sample_rate)
            });
            let main_pair = self.lane_main_pair(plan, lane, track, name, &mut warned_ports);
            let wanted =
                supported_aux_pairs(&self.renderers[lane], pairs, track, name, &mut warned);
            if wanted != self.source_outputs[lane].aux_pairs()
                || main_pair != self.source_outputs[lane].main_pair()
            {
                self.source_outputs[lane] = SourceOutput::new(main_pair, &wanted);
                self.aux_delays[lane].clear();
                changed = true;
            }
            // Returns bypass the lane chain but share the track's alignment.
            let frames = self.track_latency_plan[track]
                .saturating_sub(self.renderers[lane].latency_samples());
            let lines = &mut self.aux_delays[lane];
            lines.resize_with(wanted.len(), || StereoDelayCompensator::new(0));
            for line in lines {
                line.try_set_frames(frames)
                    .map_err(|error| error.to_string())?;
            }
        }
        self.warned_aux = warned;
        self.warned_ports = warned_ports;
        if changed {
            self.rebuild_aux_buffers();
        }
        Ok(())
    }

    /// Pair a lane reads as its main output. A routing error keeps pair 0;
    /// offline rendering refuses the same project instead.
    ///
    /// A track that asked for the main pair falls back to exactly that pair, so
    /// the message is a debug note; only a lost later pair warns, once per
    /// track.
    fn lane_main_pair(
        &self,
        plan: &oc_engine::render_cache::TrackOutputPlan<'_>,
        lane: usize,
        track: usize,
        track_name: &str,
        warned: &mut HashSet<usize>,
    ) -> usize {
        let ports = self.renderers[lane].output_ports();
        // Native sources supply their stereo mix directly without a hosted
        // port list. Only an explicit non-main request can lose a signal here.
        if ports.is_empty() && !plan.requests_non_main() {
            return 0;
        }
        match plan.pair(&ports) {
            Ok(pair) => pair,
            Err(error) => {
                if plan.requests_non_main() {
                    if warned.insert(track) {
                        log::warn!(
                            "[render_thread] {error}; track '{track_name}' plays its main pair"
                        );
                    }
                } else {
                    log::debug!(
                        "[render_thread] {error}; track '{track_name}' plays its main pair"
                    );
                }
                0
            }
        }
    }

    fn rebuild_aux_buffers(&mut self) {
        let keys: Vec<(usize, usize)> = self
            .source_outputs
            .iter()
            .enumerate()
            .flat_map(|(lane, output)| {
                let track = self.source_tracks[lane];
                output
                    .aux_pairs()
                    .iter()
                    .map(move |&pair| (track, pair))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.aux_buffers.clear();
        for key in keys {
            self.aux_buffers
                .entry(key)
                .or_insert_with(|| Vec::with_capacity(CHUNK_FRAMES * 2));
        }
    }

    /// Splice lanes built by the source worker into the live graph.
    fn splice_sources(&mut self, mut lanes: Vec<BuiltLane>) -> Result<(), String> {
        let Some(project) = self.project.clone() else {
            return Ok(());
        };
        if lanes.is_empty() {
            return Ok(());
        }
        for lane in &mut lanes {
            Self::prepare_source_chain(&mut lane.chain)?;
        }
        // New lanes append to the existing event schedule. A loop scan
        // continues at the first lane it has not prepared yet.
        for lane in lanes {
            self.pending_sources.retain(|target| *target != lane.target);
            let lane_index = self.renderers.len();
            let mut indices = Vec::with_capacity(lane.events.len());
            for mut event in lane.events {
                event.track_index = lane_index;
                indices.push(self.events.len());
                self.events.push(event);
            }
            // A hot-added lane starts at the current DSP position; notes already
            // sounding are not retriggered.
            let cursor = indices
                .iter()
                .position(|&index| self.events[index].time_samples >= self.dsp_cursor)
                .unwrap_or(indices.len());
            let mut source = lane.source;
            // The lane was built at frame zero, so hand it the project position
            // it joins at; the hairpin ramps are in project frames.
            source.set_project_frame(self.dsp_cursor);
            self.renderers.push(source);
            self.source_specs.push(lane.spec);
            self.source_outputs.push(SourceOutput::new(0, &[]));
            self.source_chains.push(lane.chain);
            self.source_tracks.push(lane.target);
            self.events_by_track.push(indices);
            self.track_event_cursors.push(cursor);
            self.sounding
                .resize(self.renderers.len() * SOUNDING_WORDS, 0);
            self.performance_events.push(Vec::new());
            self.performance_cursors.push(0);
            self.sustain_history.push(self.sustain_for_lane(lane_index));
            self.seek_controls
                .push(self.seek_controls_for_lane(lane_index));
            self.history_gaps.push(self.dsp_cursor != 0);
        }
        self.extend_instrument_horizon()?;
        self.num_tracks = project.tracks.len();
        self.refresh_source_plan(&project)
    }

    /// Render `frames` frames (at most CHUNK_FRAMES) and return the mixed output.
    ///
    /// Events are interleaved with rendering (not sent all at once) to avoid
    /// overflowing the player's internal event ringbuffer.
    #[cfg(test)]
    fn render_chunk(&mut self, frames: usize) -> Vec<f32> {
        let mut output = Vec::with_capacity(CHUNK_FRAMES * 2);
        self.render_chunk_into(frames, &mut output);
        output
    }

    fn render_chunk_into(&mut self, frames: usize, output: &mut Vec<f32>) {
        self.render_chunk_before_into(
            self.render_cursor + frames.min(CHUNK_FRAMES) as u64,
            false,
            output,
        );
    }

    fn render_chunk_before_into(&mut self, limit: u64, seek_history: bool, output: &mut Vec<f32>) {
        output.clear();
        self.waiting_for_clip = false;
        self.waiting_for_sources = false;
        let frames = (limit
            .min(self.playback_end())
            .saturating_sub(self.render_cursor))
        .min(CHUNK_FRAMES as u64) as usize;
        if frames != 0 && self.rendered_ahead.is_empty() && self.dsp_cursor == self.render_cursor {
            self.render_dsp_chunk_into(frames, seek_history, output);
            self.render_cursor = self.dsp_cursor;
            return;
        }

        while self.rendered_ahead.len() < frames * 2 {
            let dsp_frames = if seek_history {
                frames.min(limit.saturating_sub(self.dsp_cursor) as usize)
            } else {
                frames
            };
            let mut block = std::mem::take(&mut self.dsp_block);
            self.render_dsp_chunk_into(dsp_frames, seek_history, &mut block);
            let empty = block.is_empty();
            self.rendered_ahead.extend(block.iter().copied());
            self.dsp_block = block;
            if empty {
                return;
            }
        }
        output.extend(self.rendered_ahead.drain(..frames * 2));
        self.render_cursor += frames as u64;
    }

    fn render_dsp_chunk_into(&mut self, frames: usize, seek_history: bool, mixed: &mut Vec<f32>) {
        mixed.clear();
        if self.processing_failed() {
            self.processing_fault = true;
            return;
        }
        let chunk_start = self.dsp_cursor;
        let chunk_end = (chunk_start + frames.min(CHUNK_FRAMES) as u64).min(self.playback_end());
        let actual_frames = chunk_end.saturating_sub(chunk_start) as usize;
        self.waiting_for_clip = false;
        self.waiting_for_sources = false;

        if actual_frames == 0 {
            return;
        }

        let clips_ready = if seek_history {
            self.clip_lanes
                .ready_for_seek_history(chunk_start, chunk_end)
        } else {
            self.clip_lanes.ready_for(chunk_start, chunk_end)
        };
        match clips_ready {
            Ok(true) => {}
            Ok(false) => {
                self.waiting_for_clip = true;
                return;
            }
            Err(error) => {
                self.render_error = Some(error);
                return;
            }
        }
        // A lane still loading is silent, so a block where it would sound
        // waits for it. Seek history only rebuilds state: a missing lane
        // catches up on its channel state when it joins.
        if self.deferred.as_ref().is_some_and(|deferred| {
            if seek_history {
                // A deferred lane must be present from the origin for exact
                // replay. Its ordinary join restores events without DSP history.
                self.exact_seek.is_some()
            } else {
                deferred.blocks(chunk_start, chunk_end)
            }
        }) {
            self.waiting_for_sources = true;
            return;
        }

        // After the program, let delay lines and effects process silence.
        // A bounded audition supplies its own end and does not add this drain.
        let source_end = if self.play_end_frame.is_some() {
            chunk_end
        } else {
            chunk_end.min(self.total_frames)
        };
        self.dsp_pristine = false;
        // Per-track render: interleave events with synthesis
        let mut track_chunks = std::mem::take(&mut self.track_chunks);
        for buffer in &mut track_chunks {
            buffer.clear();
            buffer.resize(actual_frames * 2, 0.0);
        }
        // Auxiliary returns start at silence; capacity is kept from load.
        for buffer in self.aux_buffers.values_mut() {
            buffer.clear();
            buffer.resize(actual_frames * 2, 0.0);
        }

        match self.render_scheduled_block(
            &mut track_chunks,
            chunk_start,
            source_end,
            actual_frames,
            mixed,
        ) {
            Some(true) => {
                self.finish_scheduled_mix(&track_chunks, mixed);
                self.track_chunks = track_chunks;
            }
            Some(false) => {
                self.track_chunks = track_chunks;
                mixed.clear();
                return;
            }
            None => {
                let lanes_ok = self.render_lanes_into(
                    &mut track_chunks,
                    chunk_start,
                    source_end,
                    actual_frames,
                );
                if !lanes_ok {
                    self.track_chunks = track_chunks;
                    return;
                }

                if self.processing_failed() {
                    self.processing_fault = true;
                    self.track_chunks = track_chunks;
                    return;
                }

                // Clip lanes sit alongside the instrument sources: same track
                // buffer, before track effects and routing. The worker can
                // read spooled clips.
                if let Err(error) = self.clip_lanes.mix_prepared(chunk_start, &mut track_chunks) {
                    self.render_error = Some(error);
                    return;
                }

                // Source inserts and summing precede the parent graph exactly
                // as offline.
                self.mix_chunk_into(&mut track_chunks, actual_frames, mixed);
                self.track_chunks = track_chunks;
            }
        }
        if self.processing_failed() {
            self.processing_fault = true;
        }
        if self.render_error.is_some() || self.processing_fault {
            mixed.clear();
            return;
        }

        self.dsp_cursor = chunk_end;
        #[cfg(test)]
        self.publish_sounding_voices();
    }

    /// Publish how many notes the lanes are holding, so a test can tell a
    /// patched chain from a rebuilt project.
    #[cfg(test)]
    fn publish_sounding_voices(&self) {
        let held = self
            .sounding
            .iter()
            .map(|word| word.count_ones() as u64)
            .sum();
        self.sounding_voices.store(held, Ordering::Release);
    }

    /// Mix track chunks through the audio graph, then sum the click.
    #[cfg(test)]
    fn mix_chunk(&mut self, track_chunks: &mut [Vec<f32>], frames: usize) -> Vec<f32> {
        let mut mixed = Vec::with_capacity(frames * 2);
        if let Some(graph) = &mut self.graph {
            graph.prepare(frames).unwrap();
        }
        if self.free_meter_frames.is_empty() && self.pending_meters.is_empty() {
            self.prepare_meter_frames();
        }
        self.mix_chunk_into(track_chunks, frames, &mut mixed);
        mixed
    }

    fn mix_chunk_into(
        &mut self,
        track_chunks: &mut [Vec<f32>],
        frames: usize,
        mixed: &mut Vec<f32>,
    ) {
        if self.processing_failed() {
            self.processing_fault = true;
            mixed.clear();
            return;
        }
        self.mix_tracks_into(track_chunks, frames, mixed);
        if self.processing_failed() {
            self.processing_fault = true;
            mixed.clear();
            return;
        }
        if self.render_error.is_none() && !self.processing_fault {
            self.mix_click(mixed, self.dsp_cursor);
        }
    }

    /// Finish a block the graph scheduled with its lanes: the same checks,
    /// monitor and meter capture, and click as a staged block.
    fn finish_scheduled_mix(&mut self, track_chunks: &[Vec<f32>], mixed: &mut Vec<f32>) {
        if self.processing_failed() {
            self.processing_fault = true;
            mixed.clear();
            return;
        }
        self.finish_mix(track_chunks, mixed);
        if self.processing_failed() {
            self.processing_fault = true;
            mixed.clear();
            return;
        }
        if self.render_error.is_none() && !self.processing_fault {
            self.mix_click(mixed, self.dsp_cursor);
        }
    }

    /// Sum the metronome into one mixed block, after the master chain: the
    /// click is audition material, never part of the project's audio. It
    /// sounds on the same reference as the mix, so the chain that delays the
    /// backing audio delays the click by the same frames.
    fn mix_click(&mut self, mixed: &mut [f32], start_frame: u64) {
        if !self.click_settings.enabled || mixed.is_empty() {
            return;
        }
        let Some(clock) = self.clock.as_ref() else {
            return;
        };
        let frames = mixed.len() / 2;
        let (window_start, shift) = self.click_window(start_frame);
        let mut event_frames = frames.saturating_sub(shift);
        if self.drain_frames > 0 && self.play_end_frame.is_none() {
            event_frames =
                event_frames.min(self.total_frames.saturating_sub(window_start) as usize);
        }
        if let Err(error) = oc_audio::click::click_events_into(
            clock,
            window_start,
            event_frames,
            self.sample_rate,
            &mut self.click_events,
        ) {
            self.render_error = Some(error.to_string());
            mixed.fill(0.0);
            return;
        }
        for event in &mut self.click_events {
            event.offset += shift;
        }
        if let Err(error) = self.click.mix_prepared(
            mixed,
            &self.click_events,
            self.sample_rate,
            self.click_settings.gain(),
        ) {
            self.render_error = Some(error.to_string());
            mixed.fill(0.0);
        }
    }

    /// The timeline this block's click sounds on, and how far its first event
    /// moves into the block because of the reference delay.
    ///
    /// A block's audio sits `delay` frames behind its start, so the click reads
    /// its events from `start_frame - delay`. A run that begins inside the
    /// delay has no timeline before frame zero: its window starts at the first
    /// frame and the events move to the head by the missing amount.
    fn click_window(&self, start_frame: u64) -> (u64, usize) {
        let delay = self.chain_latency_frames.load(Ordering::Acquire);
        match start_frame.checked_sub(delay) {
            Some(window_start) => (window_start, 0),
            None => (0, (delay - start_frame) as usize),
        }
    }

    /// Emit the next count-in block. The timeline does not advance: no
    /// project audio is rendered until the count-in is over.
    #[cfg(test)]
    fn render_count_in_chunk(&mut self, frames: usize) -> Vec<f32> {
        let mut output = Vec::with_capacity(frames * 2);
        self.render_count_in_chunk_into(frames, &mut output);
        output
    }

    fn render_count_in_chunk_into(&mut self, frames: usize, out: &mut Vec<f32>) {
        out.clear();
        let Some(state) = self.count_in.as_mut() else {
            return;
        };
        let left = state.plan.frames.saturating_sub(state.emitted);
        let take = frames.min(CHUNK_FRAMES).min(left as usize);
        if take == 0 {
            return;
        }
        let start = state.emitted as usize;
        let delay = self.chain_latency_frames.load(Ordering::Acquire) as usize;
        self.click_events.clear();
        for event in &state.plan.events {
            let at = event.offset + delay;
            if at >= start && at < start + take {
                if self.click_events.len() == self.click_events.capacity() {
                    self.render_error = Some("Count-in click event capacity exceeded".into());
                    return;
                }
                self.click_events.push(ClickEvent {
                    offset: at - start,
                    accent: event.accent,
                });
            }
        }
        out.resize(take * 2, 0.0);
        if let Err(error) = self.click.mix_prepared(
            out,
            &self.click_events,
            self.sample_rate,
            self.click_settings.gain(),
        ) {
            self.render_error = Some(error.to_string());
            out.clear();
            return;
        }
        state.emitted += take as u64;
        if state.emitted >= state.plan.frames {
            // Keep the plan's allocation until the next control-plane start.
            self.completed_count_in = self.count_in.take();
        }
    }

    /// Mix track chunks through the audio graph (effects + routing + master).
    fn mix_tracks_into(
        &mut self,
        track_chunks: &mut [Vec<f32>],
        frames: usize,
        mixed: &mut Vec<f32>,
    ) {
        mixed.clear();
        mixed.resize(frames * 2, 0.0);
        let Some(graph) = self.graph.as_mut() else {
            // No graph — just sum all tracks

            for buf in track_chunks.iter() {
                for (i, &s) in buf.iter().enumerate() {
                    if i < mixed.len() {
                        mixed[i] += s;
                    }
                }
            }
            return;
        };

        if self.meter_hub.is_some() {
            for (slot, buffer) in self.meter_input_peaks.iter_mut().zip(track_chunks.iter()) {
                *slot = peak_of(buffer);
            }
        }
        let transport = self
            .transport
            .as_ref()
            .map(|t| t.at_sample(self.dsp_cursor));
        let block = PreparedGraphBlock {
            tracks: track_chunks,
            transport: transport.as_ref(),
            aux: &self.aux_buffers,
            output: mixed,
        };
        let processed = match self.block_workers.as_mut() {
            Some(workers) => graph.process_prepared_with_workers(block, workers),
            None => graph.process_prepared(block),
        };
        if let Err(error) = processed {
            self.render_error = Some(error.to_string());
            mixed.clear();
            return;
        }
        self.finish_mix(track_chunks, mixed);
    }

    /// Monitor, mono fold and meter capture after the graph has mixed a
    /// block into `mixed`.
    fn finish_mix(&mut self, track_chunks: &[Vec<f32>], mixed: &mut Vec<f32>) {
        let Some(graph) = self.graph.as_ref() else {
            return;
        };
        if graph.processing_failed() {
            self.processing_fault = true;
            mixed.clear();
            return;
        }

        let monitor = if self.meter_hub.is_some() {
            // Both readings describe the stereo mix, so they stay meaningful
            // while MONO is engaged and the listener hears the fold.
            self.correlation.push(mixed);
            self.loudness.push_interleaved(mixed);
            let mut points = [0.0f32; GONIOMETER_VALUES];
            let goniometer_points = goniometer(mixed, &mut points);
            MonitorValues {
                short_term_lufs: self.loudness.lufs().map(|value| value as f32),
                correlation: self.correlation.value(),
                goniometer: points,
                goniometer_points,
            }
        } else {
            MonitorValues::default()
        };
        // The monitor fold is the last thing before the device: it changes what
        // is heard, never what is rendered or exported.
        if self.mono_check {
            fold_to_mono(mixed);
        }
        // The picture must not run ahead of the sound: hold this chunk's meters
        // until the cursor reaches the audio the device is playing.
        if self.seek_target.is_none() && self.meter_hub.is_some() {
            let Some(mut frame) = self
                .free_meter_frames
                .pop()
                .or_else(|| self.pending_meters.pop_front().map(|pending| pending.frame))
            else {
                // Layout preparation always owns a bounded frame pool.
                self.render_error = Some("Streaming meter frames require preparation".into());
                mixed.clear();
                return;
            };
            MeterHub::capture_into(
                graph,
                &self.meter_input_peaks,
                track_chunks,
                mixed,
                monitor,
                &mut frame,
            );
            self.pending_meters.push_back(PendingMeters {
                due_frame: self.dsp_cursor,
                frame,
            });
            if let Some(hub) = &self.meter_hub {
                hub.set_mono_applied(self.mono_check);
            }
        }
    }

    /// Publish meter frames whose audio has left the ring for the device.
    fn release_meters(&mut self, cursor_frames: u64, device_frames: u64) {
        let Some(hub) = self.meter_hub.clone() else {
            return;
        };
        // A warm ring has meters queued but nothing has left the device yet.
        if cursor_frames == 0 {
            return;
        }
        let reached = cursor_frames.saturating_sub(device_frames * DEVICE_LATENCY_BLOCKS);
        while let Some(due_frame) = self.pending_meters.front().map(|p| p.due_frame) {
            if due_frame > reached {
                break;
            }
            if let Some(pending) = self.pending_meters.pop_front() {
                hub.apply(&pending.frame);
                self.free_meter_frames.push(pending.frame);
            }
        }
    }

    fn seek_to(&mut self, frame: u64) -> Result<(), String> {
        self.begin_seek(SeekTarget::Position(frame))
    }

    /// Both destinations poll transport commands between history chunks.
    fn begin_seek(&mut self, destination: SeekTarget) -> Result<(), String> {
        if self.project.is_none() {
            return Err("No streaming project loaded".into());
        }
        let interrupted_history = self
            .exact_seek
            .take()
            .filter(|_| self.seek_target.is_some());
        let interrupted_suspension = interrupted_history
            .as_ref()
            .is_some_and(seek_history::ExactSeek::suspends_tracks);
        self.seek_trace_seq = None;
        self.clear_pending_meters();
        // A reading must never average audio from two places in the timeline.
        self.loudness.reset();
        self.correlation.reset();
        let frame = match destination {
            SeekTarget::Position(frame) => frame,
            SeekTarget::LoopStart(region) => region.start,
        };
        let target = frame.min(self.timeline_end());
        let playing = self.playing;
        let play_end_frame = self.play_end_frame;
        // DSP only moves forward: a forward seek (including the warm staging)
        // can keep its history, while a backward seek rewinds the lanes to the
        // origin and replays the gap. The instruments stay instantiated.
        // An interrupted batch may already have sent note-ons at frame zero.
        // Suspended tracks still have unprocessed events until their restore
        // slices complete. Start fresh if a replacement interrupts them.
        if self.loop_replay.take().is_some()
            || ((target < self.render_cursor || interrupted_suspension) && self.dsp_cursor != 0)
        {
            self.rewind_for_seek()?;
        }
        self.playing = playing;
        self.play_end_frame = play_end_frame;
        self.seek_target = (target > self.render_cursor).then_some(target);
        self.loop_seam_fade = match destination {
            SeekTarget::Position(_) => 0,
            SeekTarget::LoopStart(_) => crate::audio::RESUME_FADE_FRAMES,
        };
        if let SeekTarget::LoopStart(region) = destination {
            if self
                .loop_chase
                .as_ref()
                .is_some_and(|chase| chase.frame != target)
            {
                self.loop_chase = None;
            }
            if self.loop_chase.is_some() || region.needs_event_history() {
                return self.restore_loop_chase(target);
            }
        }
        if matches!(destination, SeekTarget::Position(_))
            && (self.seek_target.is_some() || interrupted_history.is_some())
        {
            self.configure_exact_seek(target)?;
            if self.exact_seek.is_some() {
                self.seek_target = Some(target);
            }
        }
        self.update_preroll_deadline();
        Ok(())
    }

    fn start_playing(&mut self) {
        let was_playing = std::mem::replace(&mut self.playing, true);
        if !was_playing && let Err(error) = self.replan_exact_seek() {
            self.render_error = Some(error);
        }
        self.update_preroll_deadline();
    }

    fn update_preroll_deadline(&mut self) {
        if self.loop_seam_fade > 0 {
            self.preroll_deadline = self
                .seek_target
                .filter(|_| self.playing)
                .map(|_| std::time::Instant::now() + LOOP_PREROLL_BUDGET);
            return;
        }
        // Only a voice under an engaged pedal at this destination needs
        // exact replay. A later or already released pedal costs no seek time.
        self.preroll_deadline = self
            .seek_target
            .filter(|_| self.playing)
            .filter(|_| self.exact_seek.is_none())
            .map(|_| std::time::Instant::now() + self.preroll_budget);
    }

    /// Return every lane to the project origin while keeping its instrument.
    ///
    /// A source that cannot restore its own DSP state is rebuilt alone; the
    /// other lanes keep their instances and plugin state.
    fn rewind_for_seek(&mut self) -> Result<(), String> {
        self.joining_lane = None;
        let transport = self
            .transport
            .as_ref()
            .map(|transport| transport.at_sample(self.dsp_cursor));
        for lane in 0..self.renderers.len() {
            if !self.preview_keeps_lane(lane) || self.renderers[lane].rewind_from(transport.clone())
            {
                continue;
            }
            if self
                .deferred
                .as_ref()
                .is_some_and(|deferred| deferred.is_pending(lane))
            {
                continue;
            }
            self.rebuild_source(lane)?;
        }
        for lane in 0..self.source_chains.len() {
            if self.preview_keeps_lane(lane) {
                self.source_chains[lane].reset();
            }
        }
        if let (Some(graph), Some(project)) = (self.graph.as_mut(), self.project.as_ref())
            && graph.rewind_mixer_for_seek(project, self.touch.as_ref(), CHUNK_FRAMES)?
        {
            publish_chain_latency(&self.chain_latency_frames, graph);
            self.update_drain_frames();
        }
        for delay in self
            .source_delays
            .iter_mut()
            .chain(self.aux_delays.iter_mut().flatten())
        {
            delay.reset();
        }
        self.render_cursor = 0;
        self.dsp_cursor = 0;
        self.track_event_cursors.fill(0);
        self.performance_cursors.fill(0);
        self.sounding.fill(0);
        self.history_gaps.fill(false);
        self.history_graph_gap = false;
        self.rendered_ahead.clear();
        self.ring_prefilled = false;
        self.click.reset();
        self.meter_input_peaks.fill(0.0);
        Ok(())
    }

    /// Build a fresh instance for one lane whose source cannot rewind.
    ///
    /// Only the lane's own instrument is constructed; the graph, the other
    /// lanes and every effect chain stay where they are.
    fn rebuild_source(&mut self, lane: usize) -> Result<(), String> {
        let Some(spec) = self.source_specs.get(lane) else {
            return Err("Cannot rebuild a lane without its instrument spec".into());
        };
        let preset = spec.preset.clone();
        let params = spec.params.clone();
        let performance = spec.performance;
        let smart_disable = spec.smart_disable;
        let commands: &[oc_synth::performance::ScheduledCommand] = self
            .performance_events
            .get(lane)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tempo = self.project.as_ref().map_or(120.0, |p| p.properties.tempo);
        self.instrument_instantiations
            .fetch_add(1, Ordering::Relaxed);
        let source = if performance {
            BlockSource::new_performance(
                preset.as_ref(),
                &params,
                &self.soundfont_path,
                self.sample_rate,
                tempo,
                oc_engine::block_source::PerformanceSourcePreparation {
                    assets: &mut Default::default(),
                    commands,
                    workers: self.worker_options,
                },
                self.root.as_deref(),
            )
        } else {
            let events = self.events_by_track[lane]
                .iter()
                .map(|&index| &self.events[index].event)
                .collect::<Vec<_>>();
            BlockSource::new_streaming(
                preset.as_ref(),
                &params,
                &self.soundfont_path,
                self.sample_rate,
                tempo,
                self.root.as_deref(),
                oc_engine::block_source::StreamingSourcePreparation {
                    assets: &mut Default::default(),
                    events: &events,
                    workers: self.worker_options,
                },
            )
        }
        .map_err(|error| format!("Failed to rebuild a lane: {error}"))?;
        self.renderers[lane] = SmartSource::new(source, self.sample_rate, smart_disable);
        Ok(())
    }

    /// True when ordinary preroll has spent its wall-clock budget.
    fn preroll_expired(&self) -> bool {
        self.preroll_deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    fn finish_expired_preroll(&mut self) -> Result<(), String> {
        if let Some(target) = self.seek_target
            && self.loop_seam_fade > 0
        {
            // The partial history has already started voices and effects.
            // Reset before installing the event state from the seam.
            if self.dsp_cursor > 0 {
                self.rewind_for_seek()?;
            }
            self.restore_loop_chase(target)
        } else {
            self.abandon_preroll()
        }
    }

    /// Start at the destination instead of reconstructing the skipped gap.
    ///
    /// The audio between the previous position and the destination is not
    /// replayed, so every voice alive there is released and the channel state
    /// the destination needs is re-applied from the last event before it.
    fn abandon_preroll(&mut self) -> Result<(), String> {
        let Some(target) = self.seek_target.take() else {
            return Ok(());
        };
        log::debug!(
            "[render_thread] seek preroll spent its {:?} budget; starting at frame {target} with released voices",
            self.preroll_budget
        );
        self.preroll_deadline = None;
        self.rendered_ahead.clear();
        self.clear_pending_meters();
        self.loudness.reset();
        self.correlation.reset();
        self.render_cursor = target;
        self.dsp_cursor = target;
        self.history_gaps.fill(true);
        self.history_graph_gap = true;

        for lane in 0..self.renderers.len() {
            if self.preview_keeps_lane(lane) {
                self.restore_skipped_seek_lane(lane, target)?;
            }
        }
        Ok(())
    }

    /// At most one bounded audio chunk per command-loop iteration. Returns the
    /// frames it computed: a seek pays them before its first block.
    fn preroll_chunk(&mut self) -> u64 {
        let Some(target) = self.seek_target else {
            return 0;
        };
        let frames = if self.render_cursor < target {
            let limit = if self.loop_seam_fade > 0 {
                target.min(self.render_cursor.saturating_add(FIRST_CHUNK_FRAMES as u64))
            } else {
                target
            };
            let mut rendered = std::mem::take(&mut self.preroll_buffer);
            self.set_seek_graph_suspension(true);
            let start = self.dsp_cursor;
            self.render_chunk_before_into(limit, true, &mut rendered);
            self.set_seek_graph_suspension(false);
            self.advance_seek_progress(self.dsp_cursor.saturating_sub(start));
            let frames = (rendered.len() / 2) as u64;
            self.preroll_buffer = rendered;
            frames
        } else {
            0
        };
        if self.render_cursor == target {
            match self.finish_exact_seek_slice(target) {
                Ok(true) => {
                    self.seek_target = None;
                    self.preroll_deadline = None;
                }
                Ok(false) => {}
                Err(error) => self.render_error = Some(error),
            }
        }
        frames
    }
}

/// Auxiliary pairs a lane captures, limited to what its source declares.
///
/// Returns the pairs in plan order; an unsupported pair is dropped and warned
/// once per (track, pair) so a playback session does not repeat the message.
fn supported_aux_pairs(
    source: &SmartSource,
    requested: &[usize],
    track: usize,
    track_name: &str,
    warned: &mut HashSet<(usize, usize)>,
) -> Vec<usize> {
    if requested.is_empty() {
        return Vec::new();
    }
    let capacity = source.aux_capacity();
    let mut pairs = Vec::with_capacity(requested.len());
    for &pair in requested {
        if capacity.is_some_and(|capacity| pair < capacity) {
            pairs.push(pair);
        } else if warned.insert((track, pair)) {
            log::warn!(
                "[render_thread] track '{track_name}' sends auxiliary output {} but its instrument {}; that send is silent while streaming",
                pair + 1,
                capacity.map_or_else(
                    || "hosts no plugin outputs".to_string(),
                    |capacity| format!("declares {capacity} stereo pair(s)"),
                ),
            );
        }
    }
    pairs
}

/// Instantiate the sources for pruned lanes. Runs on the source worker so a
/// slow preset import never stalls the producer thread.
fn build_lanes(
    project: &Project,
    tracks: &[usize],
    soundfont_path: &std::path::Path,
    sample_rate: u32,
    instrument_instantiations: &AtomicU64,
    root: Option<&std::path::Path>,
    worker_options: oc_engine::render_parallel::RenderWorkerOptions,
) -> Result<Vec<BuiltLane>, String> {
    let preset_definitions = &project.presets;
    let resolved = oc_dsl::preset::resolve_cow(project)?;
    let project = resolved.as_ref();
    let settings = InterpretSettings {
        sample_rate,
        ..Default::default()
    };
    let (lane_project, lane_targets) = split_source_lanes(project)?;
    let mut lanes = Vec::new();
    let mut assets = oc_engine::block_source::StreamingSourceAssets::default();
    for (lane, &target) in lane_project.tracks.iter().zip(&lane_targets) {
        if !tracks.contains(&target) {
            continue;
        }
        let mut lane = lane.clone();
        lane.mix.volume_db = 0.0;
        lane.mix.pan = 0.0;
        lane.mix.mute = false;
        lane.mix.solo = false;
        let mut single = lane_project.clone();
        single.tracks = vec![lane.clone()];
        let events = interpret::try_interpret(&single, &settings)?;
        let has_musical = events.iter().any(|event| is_musical_event(&event.event));
        let preset = project
            .presets
            .iter()
            .find(|p| Some(&p.name) == lane.preset.as_ref());
        let messages = events.iter().map(|event| &event.event).collect::<Vec<_>>();
        let built = lane_build::build_lane(lane_build::LaneInput {
            assets: &mut assets,
            project,
            preset_definitions,
            track: &lane,
            preset,
            soundfont_path,
            sample_rate,
            root,
            events: &messages,
            silent: clip_only_lane(&project.tracks[target], &lane, has_musical),
            performance: None,
            score_scope: SoundFontScoreScope::Open,
            workers: worker_options,
            instantiations: instrument_instantiations,
        })?;
        lanes.push(BuiltLane {
            target,
            source: built.source,
            chain: built.chain,
            events,
            spec: built.spec,
        });
    }
    Ok(lanes)
}

/// Long-lived worker that builds hot-added lanes without touching the producer.
struct SourceBuilder {
    requests: Receiver<SourceWork>,
    cmd_tx: Sender<RenderCommand>,
    shutdown: Arc<AtomicBool>,
    /// Test-only delay that prices a debug instrument build.
    #[cfg(test)]
    delay_ms: Arc<AtomicU64>,
}

impl SourceBuilder {
    fn run(self) {
        #[cfg(target_os = "macos")]
        let _bridge_scope =
            oc_host::vst2_bridge::BridgeScope::enter(oc_host::vst2_bridge::BridgeMode::Streaming);
        while let Ok(work) = self.requests.recv() {
            if self.shutdown.load(Ordering::Acquire) {
                break;
            }
            #[cfg(test)]
            let delay = self.delay_ms.load(Ordering::Acquire);
            #[cfg(test)]
            if delay > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            let request = match work {
                SourceWork::Tracks(request) => request,
                SourceWork::Lane(request) => {
                    let command = match request.build() {
                        Ok(built) => RenderCommand::LaneLoaded {
                            generation: request.generation,
                            lane: request.lane,
                            built: Box::new(built),
                        },
                        Err(error) => RenderCommand::LaneLoadFailed {
                            generation: request.generation,
                            lane: request.lane,
                            error,
                        },
                    };
                    if self.cmd_tx.send(command).is_err() {
                        break;
                    }
                    continue;
                }
            };
            let result = build_lanes(
                &request.project,
                &request.tracks,
                &request.soundfont_path,
                request.sample_rate,
                &request.instrument_instantiations,
                request.root.as_deref(),
                request.worker_options,
            );
            let command = match result {
                Ok(lanes) => RenderCommand::SourcesBuilt {
                    epoch: request.epoch,
                    lanes,
                },
                Err(error) => RenderCommand::SourceBuildFailed {
                    epoch: request.epoch,
                    error,
                },
            };
            if self.cmd_tx.send(command).is_err() {
                break;
            }
        }
    }
}

fn resolve_spectrum_target(target: &str) -> Option<oc_engine::spectrum::SpectrumTarget> {
    use oc_engine::spectrum::SpectrumTarget;
    if target == "master" {
        return Some(SpectrumTarget::Master);
    }
    if let Some(name) = target.strip_prefix("bus:") {
        return Some(SpectrumTarget::Bus(name.to_string()));
    }
    if let Some(index) = target.strip_prefix("track:") {
        return index.parse().ok().map(SpectrumTarget::Track);
    }
    None
}

fn seek_or_fail(state: &mut RenderState, playback: &StreamingPlayback, target: SeekTarget) -> bool {
    match state.begin_seek(target) {
        Ok(()) => true,
        Err(error) => {
            fail_playback(state, playback, error);
            false
        }
    }
}

/// Drop all playable state after a load failure and publish the reason.
fn fail_playback(state: &mut RenderState, playback: &StreamingPlayback, error: String) {
    let run = state
        .playing
        .then(|| playback.play_applied.load(Ordering::Acquire));
    discard_failed_graph(state, playback, error, run);
}

fn discard_failed_graph(
    state: &mut RenderState,
    playback: &StreamingPlayback,
    error: String,
    interrupted_run: Option<u64>,
) {
    let meter_hub = state.meter_hub.take();
    let block_workers = state.block_workers.take();
    let instantiations = Arc::clone(&state.instrument_instantiations);
    let chain_latency = Arc::clone(&state.chain_latency_frames);
    chain_latency.store(0, Ordering::Release);
    let lane_latencies = Arc::clone(&state.lane_latencies);
    let defer_lanes = state.defer_lanes;
    let score_scope = state.score_scope;
    // A lane still building for the failed load must not match a later one.
    let lane_generation = state.lane_generation.wrapping_add(1);
    let next_epoch = state.source_epoch.wrapping_add(1);
    *state = RenderState::new(state.sample_rate);
    state.bind_worker_controls(playback);
    state.source_epoch = next_epoch;
    state.meter_hub = meter_hub;
    state.block_workers = block_workers;
    state.instrument_instantiations = instantiations;
    state.chain_latency_frames = chain_latency;
    state.lane_latencies = lane_latencies;
    state.defer_lanes = defer_lanes;
    state.score_scope = score_scope;
    state.lane_generation = lane_generation;
    playback.active.store(false, Ordering::Release);
    playback.project_loaded.store(false, Ordering::Release);
    state.publish_ends(playback);
    playback.active_sources.store(0, Ordering::Release);
    playback.meters.clear();
    playback.meters.set_unavailable(error.clone());
    // A transport poll must see the failure and its run identity together.
    playback
        .worker_report
        .lock()
        .unwrap()
        .fail(error, interrupted_run);
    invalidate_playback_buffer(playback);
}

fn invalidate_playback_buffer(playback: &StreamingPlayback) {
    playback.warm_state.store(WARM_IDLE, Ordering::Release);
    playback.ready.store(false, Ordering::Release);
    playback.waiting_for_clip.store(false, Ordering::Release);
    playback.stale_through.store(
        playback.ring_written.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
    let generation = playback
        .seek_generation
        .load(Ordering::Relaxed)
        .wrapping_add(1);
    playback.device_progress.publish(generation, None);
    playback
        .seek_generation
        .store(generation, Ordering::Release);
}

fn wait_for_clip(state: &RenderState, playback: &StreamingPlayback) -> bool {
    let waiting = state.waiting_for_clip || state.waiting_for_sources;
    playback.waiting_for_clip.store(waiting, Ordering::Release);
    if waiting {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    waiting || state.render_error.is_some()
}

/// Copy one interleaved chunk into the ring, tolerating a wrap.
fn write_ring_chunk(
    playback: &StreamingPlayback,
    producer: &mut rtrb::Producer<f32>,
    chunk: &[f32],
) {
    if let Ok(mut write_chunk) = producer.write_chunk(chunk.len()) {
        let (first, second) = write_chunk.as_mut_slices();
        let first_len = first.len().min(chunk.len());
        first[..first_len].copy_from_slice(&chunk[..first_len]);
        if first_len < chunk.len() {
            let remaining = chunk.len() - first_len;
            second[..remaining].copy_from_slice(&chunk[first_len..]);
        }
        write_chunk.commit_all();
        playback
            .ring_written
            .fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
}

/// Fold interleaved stereo to mono in place. Each frame becomes the average of
/// its two channels, so a correlated pair keeps its level and a hard-panned
/// source drops 6 dB, which is what a mono check is for.
fn fold_to_mono(buffer: &mut [f32]) {
    for frame in buffer.chunks_exact_mut(2) {
        let mono = 0.5 * (frame[0] + frame[1]);
        frame[0] = mono;
        frame[1] = mono;
    }
}

/// Sample peak of an interleaved stereo buffer; non-finite samples are ignored.
fn peak_of(buffer: &[f32]) -> f32 {
    crate::meters::finite_peak(buffer).min(16.0)
}

/// Publish the latency of the live pre-master and master chains.
fn publish_chain_latency(cell: &AtomicU64, graph: &AudioGraph) {
    let latency = u64::from(graph.pre_master_latency_samples())
        + u64::from(graph.master_chain.latency_samples());
    cell.store(latency, Ordering::Release);
}

/// Workers that share each block with the render thread. Each one adopts the
/// render thread's plugin-bridge mode, because hosted instruments and inserts
/// read it on whichever thread processes them. Without workers the render
/// thread renders every lane and chain itself.
fn spawn_block_workers() -> Option<oc_engine::block_workers::BlockWorkers> {
    let parallelism = oc_engine::render_parallel::RenderWorkerOptions::default().workers();
    if parallelism <= 1 {
        return None;
    }
    oc_engine::block_workers::BlockWorkers::new(parallelism, "ocp-block", || {
        #[cfg(target_os = "macos")]
        std::mem::forget(oc_host::vst2_bridge::BridgeScope::enter(
            oc_host::vst2_bridge::BridgeMode::Streaming,
        ));
    })
    .map_err(|error| log::warn!("[render_thread] block workers unavailable: {error}"))
    .ok()
}

/// Main render loop — runs on the background thread.
fn render_loop(
    cmd_rx: Receiver<RenderCommand>,
    mut producer: rtrb::Producer<f32>,
    playback: Arc<StreamingPlayback>,
    sample_rate: u32,
    shutdown: Arc<AtomicBool>,
    build_tx: Sender<SourceWork>,
    startup: Startup,
) {
    #[cfg(target_os = "macos")]
    let _bridge_scope =
        oc_host::vst2_bridge::BridgeScope::enter(oc_host::vst2_bridge::BridgeMode::Streaming);
    let (scope, mut prime) = match startup {
        Startup::Normal(scope) => (scope, None),
        Startup::Clip(prime) => (SoundFontScoreScope::Open, Some(prime)),
    };
    let mut state = RenderState::new(sample_rate);
    state.score_scope = scope;
    if prime.is_none() {
        state.block_workers = spawn_block_workers();
    }
    let lookahead = lookahead_frames(sample_rate);
    let ring_frames = producer.buffer().capacity() / 2;
    let mut chunk = Vec::with_capacity(CHUNK_FRAMES * 2);
    state.meter_hub = Some(Arc::clone(&playback.meters));
    state.instrument_instantiations = Arc::clone(&playback.instrument_instantiations);
    state.chain_latency_frames = Arc::clone(&playback.chain_latency_frames);
    state.bind_worker_controls(&playback);
    // This worker runs the background loader, so its loads may defer lanes.
    state.defer_lanes = prime.is_none();
    // Reset whenever a seek generation has not been acknowledged for this long.
    let mut ack_wait_started: Option<std::time::Instant> = None;
    // Seek generation and cursor where this loop opened playback, so chunk
    // sizes ramp from the opening chunk.
    let mut chunk_origin: Option<(u64, u64)> = None;
    // Loop generation already applied; a newer one invalidates the queued pass.
    let mut loop_generation = playback.loop_generation.load(Ordering::Acquire);
    #[cfg(test)]
    let mut warm_profile: Option<std::time::Instant> = None;
    #[cfg(test)]
    let mut warm_first: Option<std::time::Instant> = None;
    // No consumer to acknowledge: stage in the DSP queue and publish on Play.
    let mut warm_stage = false;
    // A refused preview keeps the prior graph available for a new load. Its
    // queued Play must report the refusal instead of starting that graph.
    let mut preview_refused = false;

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if state.processing_failed() {
            state.processing_fault = true;
            state.playing = false;
            state.paused = false;
            state.seek_target = None;
            state.warm_fill = false;
            state.rendered_ahead.clear();
            state.clear_pending_meters();
            playback.active.store(false, Ordering::Release);
            invalidate_playback_buffer(&playback);
        }
        // The monitor fold follows the hub, so a toggle takes effect on the
        // next chunk and reports back through `mono.applied`.
        state.mono_check = playback.meters.mono_requested();
        // Meters reach the UI only once the device has reached their audio.
        state.release_meters(
            playback.timeline_frames(),
            playback.device_buffer_frames.load(Ordering::Acquire),
        );
        if let Some(error) = state.take_processing_error() {
            log::error!("[render_thread] Processor failed: {error}");
            fail_playback(&mut state, &playback, error);
            continue;
        }
        if let Some(error) = state.render_error.take() {
            log::error!("[render_thread] Render failed: {error}");
            let run = state
                .playing
                .then(|| playback.play_applied.load(Ordering::Acquire));
            state.playing = false;
            state.seek_target = None;
            state.warm_fill = false;
            playback.warm_state.store(WARM_IDLE, Ordering::Release);
            playback.active.store(false, Ordering::Release);
            playback.worker_report.lock().unwrap().fail(error, run);
        }
        // Check for commands (non-blocking when playing, blocking when idle)
        let cmd = if state.playing
            || state.seek_target.is_some()
            || state.joining_lane.is_some()
            || state.warm_fill
            || state.processing_fault
        {
            cmd_rx.try_recv().ok()
        } else {
            // Block until a command arrives (saves CPU when idle)
            match cmd_rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break, // Channel closed
            }
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // A loop toggle arrives as a generation, not as a command: it has to
        // discard the pass already queued (the ring can hold the head of a
        // wrapped pass) and rebuild from where the audio is. Applied before
        // the command below, so a press that starts playback is never rewound.
        let requested_loop = playback.loop_generation.load(Ordering::Acquire);
        if requested_loop != loop_generation {
            loop_generation = requested_loop;
            state.loop_chase = None;
            // A wrap already in flight may have published after the control
            // thread cleared the previous seam.
            playback.publish_loop_seam(None);
            // A failed seek already invalidates the graph and ring. The
            // dequeued command still needs dispatch and acknowledgement.
            // A region change supersedes a loop head even during its
            // preroll. A pending user seek still owns its destination.
            if (state.playing || state.paused)
                && !state.warm_fill
                && (state.seek_target.is_none() || state.loop_seam_fade > 0)
            {
                let cursor = if state.paused {
                    playback.timeline_frames()
                } else {
                    playback.audible_frames()
                };
                if let Err(error) = state.seek_to(cursor) {
                    let run = playback.play_applied.load(Ordering::Acquire);
                    discard_failed_graph(&mut state, &playback, error, Some(run));
                } else {
                    state.ring_prefilled = false;
                    // Flush the previous generation before this one is written.
                    invalidate_playback_buffer(&playback);
                }
            }
        }

        if let Some(cmd) = cmd {
            // A rack-only save shares the project-load queue so the gesture
            // release cannot overtake its saved value.
            let rack_macro = match &cmd {
                RenderCommand::SavedRackMacro { edit, .. } => Some(edit.clone()),
                _ => None,
            };
            // Ack on every exit (including rejected requests), after command
            // state/ring invalidation is visible. A newer Pause still owns its
            // independent output gate and cannot be undone by this ack.
            struct PositionAck<'a>(Option<&'a AtomicU64>);
            impl Drop for PositionAck<'_> {
                fn drop(&mut self) {
                    if let Some(applied) = self.0 {
                        applied.fetch_add(1, Ordering::Release);
                    }
                }
            }
            let _position_ack = PositionAck(
                matches!(
                    &cmd,
                    RenderCommand::Play { .. }
                        | RenderCommand::Seek { .. }
                        | RenderCommand::SeekWithTrace { .. }
                )
                .then_some(&playback.position_applied),
            );
            match cmd {
                RenderCommand::EndPresetMacroPreview {
                    preset,
                    index,
                    token,
                } => {
                    if let Some(macros) = &state.preset_macros {
                        macros.end(&preset, index, &token);
                    }
                }
                #[cfg(test)]
                RenderCommand::TestBarrier { entered, release } => {
                    let _ = entered.send(());
                    let _ = release.recv();
                }
                #[cfg(test)]
                RenderCommand::TestPrerollBudget(budget) => {
                    state.preroll_budget = budget;
                }
                RenderCommand::Play {
                    start_frame,
                    resume,
                    end_frame,
                } => {
                    // The worker alone advances position_applied, once per Play
                    // or Seek on exit. Later presses may already be queued.
                    let run = playback
                        .position_applied
                        .load(Ordering::Relaxed)
                        .wrapping_add(1);
                    if state.project.is_none() || preview_refused {
                        // A queued repair cannot start this rejected request.
                        // Retain the cause even if the repair wins the next poll.
                        let mut report = playback.worker_report.lock().unwrap();
                        if let Some(reason) = report.failure_reason() {
                            report.interrupted = Some(InterruptedRun { run, reason });
                        }
                        log::warn!("[render_thread] No project loaded, ignoring Play");
                        continue;
                    }
                    // A preview bound covers this run and is cleared by the next Play.
                    state.play_end_frame = end_frame;
                    state.publish_ends(&playback);
                    // Any press ends the staging phase; playback owns the queue.
                    state.warm_fill = false;
                    warm_stage = false;
                    if playback.warm_state.load(Ordering::Acquire) == WARM_BUILDING {
                        playback.warm_state.store(WARM_IDLE, Ordering::Release);
                    }
                    // The warm ring already holds audio for this exact position:
                    // the press only enables the consumer, it does not render.
                    // An explicit seek to that same position needs no flush.
                    let count_in_pending = state.armed_count_in.is_some();
                    let warm_ring = !count_in_pending
                        && state.play_end_frame.is_none()
                        && state.ring_prefilled
                        && state.warm_ring_start_frame == start_frame
                        && playback.callback_generation.load(Ordering::Acquire)
                            == playback.seek_generation.load(Ordering::Acquire);
                    if warm_ring {
                        state.ring_prefilled = false;
                        state.paused = false;
                        state.seek_target = None;
                        state.start_playing();
                        // An older seek can land after warm-up was requested.
                        // Publish the ring's actual origin before enabling output.
                        playback.warm_state.store(WARM_READY, Ordering::Release);
                        playback.ready.store(true, Ordering::Release);
                        playback.publish_play_run(start_frame, run);
                        playback.active.store(true, Ordering::Release);
                        continue;
                    }
                    if !count_in_pending && resume && state.paused && state.seek_target.is_none() {
                        // Only the explicit preview press promotes a parked clip.
                        if prime.take().is_some() {
                            state.block_workers = spawn_block_workers();
                        }
                        state.paused = false;
                        state.start_playing();
                        playback.publish_play_run(playback.timeline_frames(), run);
                        playback.active.store(true, Ordering::Release);
                        continue;
                    }
                    let start_frame = start_frame.min(state.timeline_end());
                    state.paused = false;
                    // A fresh play starts with the count-in armed since the
                    // press; a resume keeps the run's mapping. Either way the
                    // count-in frames are not part of the timeline cursor.
                    let count_in = match state.armed_count_in.take() {
                        Some(plan) => {
                            let frames = plan.frames;
                            // This Play invalidates the ring, so any count-in
                            // rendered before it is gone. Sound the whole plan
                            // again from a clean click.
                            state.click.reset();
                            state.completed_count_in = None;
                            state.count_in = Some(CountInState { plan, emitted: 0 });
                            frames
                        }
                        None => {
                            state.count_in = None;
                            0
                        }
                    };
                    if (state.loop_replay.is_some()
                        || state.seek_target.unwrap_or(state.render_cursor) != start_frame)
                        && let Err(error) = state.seek_to(start_frame)
                    {
                        discard_failed_graph(&mut state, &playback, error, Some(run));
                        continue;
                    }
                    state.start_playing();
                    state.ring_prefilled = false;
                    // Invalidate before enabling output so a running callback
                    // flushes stale audio instead of playing it.
                    playback.active.store(false, Ordering::Release);
                    invalidate_playback_buffer(&playback);
                    // Publish the count-in only after the flush, so a callback
                    // cannot spend the new count-in on the previous ring.
                    playback
                        .count_in_start
                        .store(start_frame, Ordering::Release);
                    playback.count_in_frames.store(count_in, Ordering::Release);
                    playback
                        .progress()
                        .remaining
                        .store(count_in, Ordering::Release);
                    playback.publish_play_run(start_frame, run);
                    playback.active.store(true, Ordering::Release);
                }
                RenderCommand::Click { settings } => {
                    state.click_settings = settings;
                    if !settings.enabled {
                        state.click.reset();
                    }
                }
                RenderCommand::CountIn { plan } => {
                    state.click.reset();
                    state.armed_count_in = (plan.frames > 0).then(|| plan.clone());
                    state.count_in = (plan.frames > 0).then_some(CountInState {
                        plan: CountInPlan {
                            frames: plan.frames,
                            events: plan.events,
                        },
                        emitted: 0,
                    });
                    playback
                        .count_in_frames
                        .store(plan.frames, Ordering::Release);
                    playback
                        .progress()
                        .remaining
                        .store(plan.frames, Ordering::Release);
                }
                RenderCommand::Pause => {
                    state.playing = false;
                    state.update_preroll_deadline();
                    state.paused = true;
                    state.count_in = None;
                    // Keep the count-in cursor mapping: the ring still holds
                    // the count-in, and a resume must not count it as timeline.
                    state.armed_count_in = None;
                    playback.active.store(false, Ordering::Release);
                    state.loudness.reset();
                    state.correlation.reset();
                }
                RenderCommand::Seek { frame } | RenderCommand::SeekWithTrace { frame, .. } => {
                    let seq = match cmd {
                        RenderCommand::SeekWithTrace { seq, .. } => seq,
                        _ => None,
                    };
                    // Reject the position without replacing the original
                    // failure with a second error for the discarded project.
                    if (state.project.is_none() || preview_refused)
                        && playback.worker_report.lock().unwrap().error.is_some()
                    {
                        continue;
                    }
                    // A seek to the opening frame already staged by warm-up
                    // can keep that lookahead for the first Play.
                    if !state.playing
                        && (state.warm_fill || state.ring_prefilled)
                        && frame == state.warm_ring_start_frame
                    {
                        continue;
                    }
                    if !seek_or_fail(&mut state, &playback, SeekTarget::Position(frame)) {
                        continue;
                    }
                    state.seek_trace_seq = seq;
                    state.publish_seek_history(&playback.first_block);
                    // The opening lookahead belongs to the previous position.
                    state.warm_fill = false;
                    warm_stage = false;
                    state.count_in = None;
                    state.armed_count_in = None;
                    invalidate_playback_buffer(&playback);
                    playback.count_in_frames.store(0, Ordering::Release);
                    playback.progress().remaining.store(0, Ordering::Release);
                    state.ring_prefilled = false;
                    playback
                        .progress()
                        .cursor
                        .store(frame.min(state.timeline_end()), Ordering::Release);
                }
                RenderCommand::Stop => {
                    state.playing = false;
                    state.paused = false;
                    // Reset lazily on next Play; a subsequent project replacement
                    // must not pay for reloading the discarded source graph first.
                    state.seek_target = None;
                    state.preroll_deadline = None;
                    state.exact_seek = None;
                    state.clear_seek_history(&playback.first_block);
                    state.ring_prefilled = false;
                    state.count_in = None;
                    state.armed_count_in = None;
                    invalidate_playback_buffer(&playback);
                    playback.count_in_frames.store(0, Ordering::Release);
                    playback.progress().remaining.store(0, Ordering::Release);
                    playback.active.store(false, Ordering::Release);
                    playback.progress().cursor.store(0, Ordering::Release);
                    state.clear_pending_meters();
                    state.loudness.reset();
                    state.correlation.reset();
                    playback.meters.clear();
                }
                RenderCommand::TrackPreviewChanged {
                    project,
                    soundfont_path,
                    root,
                    start_frame,
                } => {
                    {
                        let mut report = playback.worker_report.lock().unwrap();
                        report.queued = report.queued.saturating_sub(1);
                        report.error = None;
                    }
                    playback.project_loaded.store(false, Ordering::Release);
                    playback.project_loads.fetch_add(1, Ordering::Relaxed);
                    warm_stage = false;
                    state.clear_seek_history(&playback.first_block);
                    match LoadRoot::resolve(root, &project).and_then(|root| {
                        state.load_track_preview(
                            Cow::Owned(*project),
                            soundfont_path,
                            root,
                            start_frame,
                        )
                    }) {
                        Ok(()) => {
                            preview_refused = false;
                            state.playing = false;
                            state.paused = false;
                            state.clear_pending_meters();
                            state.publish_ends(&playback);
                            playback
                                .active_sources
                                .store(state.renderers.len() as u64, Ordering::Release);
                            playback.mark_project_loaded();
                        }
                        Err(error) => {
                            preview_refused = true;
                            state.playing = false;
                            state.warm_fill = false;
                            state.ring_prefilled = false;
                            playback.active.store(false, Ordering::Release);
                            playback.worker_report.lock().unwrap().fail(error, None);
                        }
                    }
                    invalidate_playback_buffer(&playback);
                }
                RenderCommand::ProjectChanged {
                    mut project,
                    soundfont_path,
                    root,
                    warm,
                }
                | RenderCommand::SavedRackMacro {
                    mut project,
                    soundfont_path,
                    root,
                    warm,
                    ..
                } => {
                    preview_refused = false;
                    {
                        let mut report = playback.worker_report.lock().unwrap();
                        report.queued = report.queued.saturating_sub(1);
                        report.error = None;
                    }
                    let root = match LoadRoot::resolve(root, &project) {
                        Ok(root) => root,
                        Err(error) => {
                            let run = state
                                .playing
                                .then(|| playback.play_applied.load(Ordering::Acquire));
                            discard_failed_graph(&mut state, &playback, error, run);
                            continue;
                        }
                    };
                    if state.playing
                        && rack_macro.as_ref().is_some_and(|edit| {
                            state.try_commit_rack_macro(
                                &mut project,
                                &soundfont_path,
                                root.as_deref(),
                                edit,
                            )
                        })
                    {
                        state.source_signature = None;
                        state.project = Some(*project);
                        playback.mark_project_loaded();
                        continue;
                    }
                    let was_playing = state.playing;
                    let current_frame = playback.timeline_frames();
                    playback.project_loaded.store(false, Ordering::Release);
                    playback.project_loads.fetch_add(1, Ordering::Relaxed);
                    let prepare_from = if was_playing { current_frame } else { 0 };
                    state.clear_seek_history(&playback.first_block);
                    let loaded = state
                        .refresh_clip_gains(*project, &soundfont_path, root.as_deref())
                        .and_then(|remaining| {
                            match (remaining, prime.as_mut().and_then(|p| p.lanes.take())) {
                                (None, _) => Ok(()),
                                (Some(project), Some(lanes)) => state.replace_project(
                                    Cow::Owned(project),
                                    soundfont_path,
                                    ClipLoad::Prepared(lanes),
                                    None,
                                ),
                                (Some(project), None) => state.load_project_from(
                                    Cow::Owned(project),
                                    soundfont_path,
                                    root,
                                    prepare_from,
                                ),
                            }
                        });
                    if let Err(error) = loaded {
                        log::error!("[render_thread] Project load failed: {error}");
                        // A subsequent reload may succeed before the next poll.
                        // That recovers the graph, but not the interrupted run.
                        let run =
                            was_playing.then(|| playback.play_applied.load(Ordering::Acquire));
                        discard_failed_graph(&mut state, &playback, error, run);
                        continue;
                    }
                    state.playing = was_playing;
                    state.clear_pending_meters();
                    // Already a fresh state; no second SoundFont reload needed.
                    state.seek_target = (was_playing && current_frame > 0)
                        .then_some(current_frame.min(state.total_frames));
                    invalidate_playback_buffer(&playback);
                    state.publish_ends(&playback);
                    playback
                        .active_sources
                        .store(state.renderers.len() as u64, Ordering::Release);
                    if warm
                        && !was_playing
                        && state
                            .renderers
                            .iter()
                            .all(SmartSource::can_prefill_before_play)
                    {
                        state.warm_fill = true;
                        warm_stage = false;
                        playback.warm_state.store(WARM_BUILDING, Ordering::Release);
                        #[cfg(test)]
                        {
                            warm_profile = Some(std::time::Instant::now());
                            warm_first = None;
                        }
                    }
                    playback.mark_project_loaded();
                    log::info!(
                        "[render_thread] Project loaded: {} tracks, {:.1}s duration",
                        state.num_tracks,
                        state.total_frames as f64 / sample_rate as f64
                    );
                }
                RenderCommand::MixerChanged {
                    project,
                    soundfont_path,
                    requested_ns,
                } => {
                    let was_playing = state.playing;
                    let current_frame = playback.timeline_frames();
                    match state.apply_mixer(&project, soundfont_path) {
                        Ok(MixerOutcome::Patched) => {
                            state.update_drain_frames();
                            state.publish_ends(&playback);
                            if let Err(error) = state.replan_exact_seek() {
                                fail_playback(&mut state, &playback, error);
                            }
                        }
                        Ok(MixerOutcome::Reloaded) => {
                            state.playing = was_playing;
                            state.clear_pending_meters();
                            state.seek_target = (current_frame > 0)
                                .then_some(current_frame.min(state.timeline_end()));
                            invalidate_playback_buffer(&playback);
                            state.publish_ends(&playback);
                            playback.mark_project_loaded();
                            playback
                                .active_sources
                                .store(state.renderers.len() as u64, Ordering::Release);
                        }
                        Ok(MixerOutcome::NeedsSources { tracks }) => {
                            // The instruments are built on the source worker; this
                            // thread keeps producing the lanes it already owns.
                            playback
                                .first_block
                                .begin_at(requested_ns, StartPath::LaneUnmute);
                            state.publish_ends(&playback);
                            let _ =
                                build_tx.send(SourceWork::Tracks(Box::new(SourceBuildRequest {
                                    epoch: state.source_epoch,
                                    worker_options: state.worker_options,
                                    project: *project,
                                    tracks,
                                    soundfont_path: state.soundfont_path.clone(),
                                    sample_rate,
                                    instrument_instantiations: Arc::clone(
                                        &state.instrument_instantiations,
                                    ),
                                    root: state.root.clone(),
                                })));
                        }
                        Err(error) => {
                            log::error!("[render_thread] Mixer change failed: {error}");
                            fail_playback(&mut state, &playback, error);
                        }
                    }
                }
                RenderCommand::ChainChanged {
                    project,
                    soundfont_path,
                } => {
                    let was_playing = state.playing;
                    let current_frame = playback.timeline_frames();
                    match state.apply_chain_change(&project, soundfont_path) {
                        Ok(ChainOutcome::Patched { chains }) => {
                            if let Some(graph) = state.graph.as_ref() {
                                publish_chain_latency(&state.chain_latency_frames, graph);
                            }
                            // Audio staged while stopped was rendered with the
                            // previous chain; the next press must render with
                            // this one.
                            if !was_playing && !state.paused {
                                state.discard_staged_audio(&playback);
                            }
                            state.update_drain_frames();
                            state.publish_ends(&playback);
                            playback.chain_patches.fetch_add(chains, Ordering::Relaxed);
                            if let Err(error) = state.replan_exact_seek() {
                                fail_playback(&mut state, &playback, error);
                            }
                        }
                        Ok(ChainOutcome::Reloaded) => {
                            state.playing = was_playing;
                            state.clear_pending_meters();
                            state.seek_target = (current_frame > 0)
                                .then_some(current_frame.min(state.timeline_end()));
                            invalidate_playback_buffer(&playback);
                            state.publish_ends(&playback);
                            playback.mark_project_loaded();
                            playback
                                .active_sources
                                .store(state.renderers.len() as u64, Ordering::Release);
                        }
                        Err(error) => {
                            log::error!("[render_thread] Chain change failed: {error}");
                            fail_playback(&mut state, &playback, error);
                        }
                    }
                    playback.chain_applied.fetch_add(1, Ordering::Release);
                }
                RenderCommand::SourcesBuilt { epoch, lanes } => {
                    if epoch != state.source_epoch {
                        log::debug!("[render_thread] Dropping a stale source build");
                        continue;
                    }
                    if let Err(error) = state
                        .splice_sources(lanes)
                        .and_then(|()| state.replan_exact_seek())
                    {
                        log::error!("[render_thread] Hot source splice failed: {error}");
                        fail_playback(&mut state, &playback, error);
                        continue;
                    }
                    playback
                        .active_sources
                        .store(state.renderers.len() as u64, Ordering::Release);
                    state.publish_ends(&playback);
                    // The rebuilt lane is part of the mix from here on.
                    playback.first_block.mark_spliced();
                }
                RenderCommand::SourceBuildFailed { epoch, error } => {
                    if epoch != state.source_epoch {
                        continue;
                    }
                    log::error!("[render_thread] Hot source build failed: {error}");
                    fail_playback(&mut state, &playback, error);
                }
                RenderCommand::LaneLoaded {
                    generation,
                    lane,
                    built,
                } => {
                    if state
                        .deferred
                        .as_ref()
                        .is_none_or(|deferred| deferred.generation != generation)
                    {
                        log::debug!("[render_thread] Dropping a lane built for a replaced load");
                        continue;
                    }
                    if let Err(error) = state.admit_lane(lane, *built) {
                        log::error!("[render_thread] A background lane failed to join: {error}");
                        fail_playback(&mut state, &playback, error);
                        continue;
                    }
                    state.publish_ends(&playback);
                }
                RenderCommand::LaneLoadFailed {
                    generation,
                    lane,
                    error,
                } => {
                    if state
                        .deferred
                        .as_ref()
                        .is_none_or(|deferred| deferred.generation != generation)
                    {
                        continue;
                    }
                    log::error!("[render_thread] Background lane {lane} failed to load: {error}");
                    fail_playback(&mut state, &playback, error);
                }
                RenderCommand::Spectrum { target } => {
                    state.set_spectrum_target(target);
                    if let Err(error) = state.replan_exact_seek() {
                        fail_playback(&mut state, &playback, error);
                    }
                    if state.spectrum_target.is_none() {
                        playback.meters.clear_spectrum();
                    }
                }
                RenderCommand::Shutdown => {
                    break;
                }
            }
        }

        if state.processing_fault {
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        // Only one lane load is outstanding. Finish its event state before
        // requesting the next lane or producing audio with this one.
        if state.joining_lane.is_some() {
            if let Err(error) = state.resume_joining_lane() {
                fail_playback(&mut state, &playback, error);
            }
            continue;
        }
        state.request_deferred_lane(
            &build_tx,
            playback
                .loop_region()
                .filter(|_| playback.loop_enabled())
                .map(|region| (region.start, region.end)),
        );
        state.publish_lane_progress();

        if state.warm_fill {
            // Publish the opening lookahead straight into the ring while the
            // consumer is idle, so a press only has to enable output.
            let acked = playback.callback_generation.load(Ordering::Acquire)
                == playback.seek_generation.load(Ordering::Acquire);
            if !acked && !warm_stage {
                // A running consumer flushes the previous generation first.
                let waited = ack_wait_started.get_or_insert_with(std::time::Instant::now);
                if waited.elapsed() < ACK_TIMEOUT {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                // No consumer at all: keep the old staging path for the press.
                warm_stage = true;
            }
            ack_wait_started = None;
            let queued = if warm_stage {
                state.rendered_ahead.len() / 2
            } else {
                ring_frames
                    .saturating_sub(producer.slots() / 2)
                    .min(lookahead)
            };
            let remaining = if warm_stage {
                state.playback_end().saturating_sub(state.dsp_cursor)
            } else {
                state.playback_end().saturating_sub(state.render_cursor)
            } as usize;
            let mut frames = CHUNK_FRAMES
                .min(lookahead.saturating_sub(queued))
                .min(remaining);
            // Warm only up to the loop end, so the first press does not hear
            // audio the loop would never play.
            if let Some(region) = playback.loop_region() {
                let cursor = if warm_stage {
                    state.dsp_cursor
                } else {
                    state.render_cursor
                };
                let end = region.end.min(state.timeline_end());
                if end > cursor {
                    frames = frames.min((end - cursor) as usize);
                } else {
                    frames = 0;
                }
            }
            if frames == 0 || (!warm_stage && producer.slots() < frames * 2) {
                state.warm_fill = false;
                playback.warm_state.store(WARM_READY, Ordering::Release);
                #[cfg(test)]
                if let Some(start) = warm_profile {
                    crate::profile_phase("warm_total", start);
                }
                continue;
            }
            if !warm_stage && !state.ring_prefilled {
                state.warm_ring_start_frame = state.render_cursor;
            }
            if warm_stage {
                state.render_dsp_chunk_into(frames, false, &mut chunk);
            } else {
                state.render_chunk_into(frames, &mut chunk);
            }
            if wait_for_clip(&state, &playback) {
                continue;
            }
            if chunk.is_empty() {
                state.warm_fill = false;
                playback.warm_state.store(WARM_READY, Ordering::Release);
                #[cfg(test)]
                if let Some(start) = warm_profile {
                    crate::profile_phase("warm_total", start);
                }
                continue;
            }
            if warm_stage {
                state.rendered_ahead.extend(chunk.iter().copied());
            } else {
                playback.first_block.add_rendered((chunk.len() / 2) as u64);
                write_ring_chunk(&playback, &mut producer, &chunk);
                state.ring_prefilled = true;
                playback.ready.store(true, Ordering::Release);
            }
            #[cfg(test)]
            if warm_first.is_none() {
                warm_first = Some(std::time::Instant::now());
                if let Some(start) = warm_profile {
                    crate::profile_phase("warm_first_chunk", start);
                }
            }
            continue;
        }

        if let Some(target) = state.seek_target {
            if state.loop_replay.is_some() {
                if let Err(error) = state.resume_loop_chase(target) {
                    fail_playback(&mut state, &playback, error);
                }
                continue;
            }
            if state.preroll_expired() {
                if let Err(error) = state.finish_expired_preroll() {
                    fail_playback(&mut state, &playback, error);
                }
                continue;
            }
            let computed = state.preroll_chunk();
            state.publish_seek_history(&playback.first_block);
            if wait_for_clip(&state, &playback) {
                continue;
            }
            playback.first_block.add_rendered(computed);
            continue; // Recheck transport commands before another chunk.
        }

        // The count-in sounds before the timeline: click only, playhead still.
        if state.playing && state.count_in.is_some() {
            let frames = CHUNK_FRAMES;
            if producer.slots() < frames * 2 {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
            state.render_count_in_chunk_into(frames, &mut chunk);
            if !chunk.is_empty() {
                playback.first_block.add_rendered((chunk.len() / 2) as u64);
                write_ring_chunk(&playback, &mut producer, &chunk);
                playback.ready.store(true, Ordering::Release);
            }
            continue;
        }

        // Session loop: never render past the region end, then rebuild the pass
        // from its start. The rebuild runs while the ring still holds the tail
        // of the pass just rendered, so the seam is a fade instead of a callback
        // of silence; the playhead wraps where that audio does, not here.
        if state.playing
            && state.play_end_frame.is_none()
            && let Some(region) = playback.armed_loop_region()
            && let Some(start) = region.wrap_target(state.render_cursor, state.timeline_end())
        {
            let seam = LoopRegion {
                start,
                end: region.end.min(state.timeline_end()),
            };
            playback.publish_loop_seam(Some(seam));
            seek_or_fail(&mut state, &playback, SeekTarget::LoopStart(seam));
            continue;
        }

        // Render ahead if playing and the ring buffer still has room
        if state.playing && state.render_cursor < state.playback_end() {
            // Only the callback owns the consumer, so wait for it to discard the
            // previous generation before publishing. The wait is bounded: a
            // stream that never acks must not wedge the producer.
            // A priming worker has a fresh empty ring and no device to
            // acknowledge the initial generation. There is nothing to flush.
            if prime.is_none()
                && playback.callback_generation.load(Ordering::Acquire)
                    != playback.seek_generation.load(Ordering::Acquire)
            {
                let waited = ack_wait_started.get_or_insert_with(std::time::Instant::now);
                if waited.elapsed() < ACK_TIMEOUT {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
            } else {
                ack_wait_started = None;
            }

            // Keep a bounded lookahead: the ring is capacity, not a fill target,
            // so a mixer edit is heard within one window instead of two seconds.
            let queued_samples = ring_frames * 2 - producer.slots();
            let generation = playback.seek_generation.load(Ordering::Acquire);
            if !playback.ready.load(Ordering::Acquire) {
                chunk_origin = Some((generation, state.render_cursor));
            }
            // A generation this loop did not open (a warm ring) starts full.
            let mut frames = match chunk_origin {
                Some((opened, origin)) if opened == generation => {
                    next_chunk_frames(state.render_cursor.saturating_sub(origin) as usize)
                }
                _ => CHUNK_FRAMES,
            };
            // A chunk that crosses the region end is shortened, so no audio
            // past the loop point is ever rendered or queued.
            if state.play_end_frame.is_none()
                && let Some(region) = playback.loop_region()
            {
                let end = region.end.min(state.timeline_end());
                if end > state.render_cursor {
                    frames = frames.min((end - state.render_cursor) as usize);
                }
            }
            let chunk_stereo_samples = frames * 2;

            // The chunk that opens a wrapped pass goes into the ring even when
            // the lookahead is full: the pass behind the seam is what keeps the
            // callback fed until this chunk is ready.
            let seam_head = state.loop_seam_fade > 0;
            if (seam_head || queued_samples + chunk_stereo_samples <= lookahead * 2)
                && producer.slots() >= chunk_stereo_samples
            {
                state.render_chunk_into(frames, &mut chunk);
                if wait_for_clip(&state, &playback) {
                    continue;
                }
                fade_closed_loop_pass(
                    &mut chunk,
                    state.render_cursor,
                    state.timeline_end(),
                    playback.armed_loop_region(),
                    state.play_end_frame.is_some(),
                );
                if state.loop_seam_fade > 0 {
                    let frames = chunk.len() / 2;
                    crate::audio::fade_in_head(&mut chunk, frames, &mut state.loop_seam_fade);
                }

                if chunk.is_empty() {
                    // Reached end of project
                    state.playing = false;
                    playback.active.store(false, Ordering::Release);
                    state.clear_pending_meters();
                    playback.meters.clear();
                    continue;
                }

                playback.first_block.add_rendered((chunk.len() / 2) as u64);

                // Write chunk to ring buffer
                write_ring_chunk(&playback, &mut producer, &chunk);

                // Signal ready after first chunk
                if !playback.ready.load(Ordering::Acquire) {
                    playback.ready.store(true, Ordering::Release);
                }
                // Use the normal opening ramp. Stage enough for a large
                // device callback, or all remaining frames of a short clip.
                if let Some(prime) = &prime
                    && (state.render_cursor >= state.playback_end()
                        || queued_samples + chunk.len() >= CHUNK_FRAMES * 2)
                {
                    prime.park(&mut state, &playback);
                }
            } else {
                // Spend idle lookahead on a late loop, yielding after each
                // slice to recheck the ring and transport commands.
                if state.play_end_frame.is_none()
                    && let Some(mut region) = playback.armed_loop_region()
                {
                    region.end = region.end.min(state.timeline_end());
                    if region.start < region.end
                        && region.needs_event_history()
                        && state.prepare_loop_slice(region.start)
                    {
                        continue;
                    }
                }
                // Lookahead is full — sleep briefly to avoid busy-waiting
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        } else if state.playing && state.render_cursor >= state.playback_end() {
            // Finished rendering — wait for audio callback to drain the buffer
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "render_thread/source_lane_tests.rs"]
mod source_lane_tests;

#[cfg(test)]
#[path = "render_thread/owned_touch_tests.rs"]
mod owned_touch_tests;

#[path = "render_thread/lane_render.rs"]
mod lane_render;

#[cfg(test)]
#[path = "render_thread/stream_budget_tests.rs"]
mod stream_budget_tests;

#[cfg(test)]
#[path = "render_thread/deferred_lane_tests.rs"]
mod deferred_lane_tests;
