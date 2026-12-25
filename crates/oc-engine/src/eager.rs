//! Idle preparation for disposable master ranges and private clip streams.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use oc_dsl::ast::Project;

use crate::render_cache::{
    EagerMedia, ForegroundMedia, RangeRenderOutput, RangeRenderRequest, RenderCache,
};
use crate::render_cancel::CancelToken;
use crate::render_parallel::RenderWorkerOptions;

mod admit;
pub(crate) use admit::bounded_score_witness;

/// Qualify a disposable streaming clip and pin any ready automatic OpenSynth
/// trims on its private score. A miss leaves the score untouched. Speculative
/// streaming uses only self-contained native sources and completed trims.
pub fn prepare_clip_stream(project: &mut Project, sample_rate: u32) -> bool {
    admit::clip_stream(project, sample_rate, crate::loudness::ready_native_trim)
}
#[cfg(test)]
mod tests;

const IDLE_DELAY: Duration = Duration::from_millis(350);
const RESIDENT_BYTES: usize = 8 * 1024 * 1024;
const RESIDENT_SLOTS: usize = 8;
const MEDIA_SNAPSHOT_SLOTS: usize = 4;
const RENDER_WORKERS: NonZeroUsize = NonZeroUsize::new(2).unwrap();
static ACTIVE_RENDERS: AtomicUsize = AtomicUsize::new(0);
static RESIDENT_WINDOWS: AtomicUsize = AtomicUsize::new(0);
static RESIDENT_MEDIA_SNAPSHOTS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static MEDIA_TESTS: Mutex<()> = Mutex::new(());

/// Immutable inputs to a prepared master audition for the current document.
pub struct EagerInput {
    pub revision: u64,
    pub project: Arc<Project>,
    pub soundfont: PathBuf,
    pub resource_root: Option<PathBuf>,
    pub sample_rate: u32,
    pub pre_roll_seconds: f64,
}

/// Cumulative outcomes for one session, including requests refused at admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EagerStats {
    pub queued: u64,
    pub coalesced: u64,
    pub started: u64,
    pub cancelled: u64,
    pub refused: u64,
    pub published: u64,
    pub streams_prepared: u64,
    pub hits: u64,
    pub last_refusal: Option<EagerRefusal>,
}

/// Stable categories for declined speculative work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EagerRefusal {
    Busy,
    Snapshot,
    Window,
    Score,
    Media,
    Calibration,
    Render,
    Retention,
    Panicked,
}

/// One owner per workspace. All listening clients use the same pending job and
/// resident master. The foreground can always fall through to its regular path.
#[derive(Default)]
pub struct EagerAuditions {
    shared: Arc<Shared>,
}

/// A foreground render holds this across its own work. Dropping it allows a
/// still-pending intent to debounce again.
#[must_use]
pub struct EagerForeground {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    // Limit concurrent foreground probes to one retained snapshot at a time.
    reader: Mutex<()>,
    hits: AtomicU64,
}

#[derive(Default)]
struct State {
    revision: Option<u64>,
    document: u64,
    ticket: u64,
    pending: Option<Job>,
    active: Option<Active>,
    ready: Option<Arc<Resident<Ready>>>,
    media: Option<Arc<Resident<ForegroundMedia>>>,
    foreground: usize,
    transport_active: bool,
    worker_started: bool,
    shutdown: bool,
    stats: EagerStats,
}

/// The listening position after the client resolves it against the published clock.
#[derive(Clone, Copy, Debug)]
pub enum EagerTarget {
    Cursor(u64),
    Range { start_sample: u64, end_sample: u64 },
}

type MasterSnapshot = Box<dyn FnOnce() -> Option<(EagerInput, EagerTarget)> + Send>;
type StreamPreparation = Box<dyn FnOnce(&CancelToken) -> Result<(), EagerRefusal> + Send>;

enum Snapshot {
    Master(MasterSnapshot),
    Stream(StreamPreparation),
}

#[derive(PartialEq, Eq)]
enum Intent {
    Deferred([u64; 3]),
    Stream(oc_dsl::authored::ClipId),
    Known {
        cursor: u64,
        options: PlaybackOptions,
    },
}

struct Job {
    revision: u64,
    ticket: u64,
    intent: Intent,
    ready_at: Instant,
    snapshot: Snapshot,
}

struct Work {
    revision: u64,
    ticket: u64,
    cancel: CancelToken,
    snapshot: Snapshot,
}

struct Active {
    intent: Intent,
    cancel: CancelToken,
}

struct Ready {
    revision: u64,
    document: u64,
    options: PlaybackOptions,
    cache: Mutex<RenderCache>,
}

struct Resident<T> {
    value: T,
    permit: Reservation,
}

/// Permission for the current listening request to offer decoded media.
#[derive(Clone)]
pub(crate) struct MediaCapture {
    shared: Weak<Shared>,
    revision: u64,
    document: u64,
}

/// The reservation follows the media from capture until its final reader.
pub(crate) struct CapturedMedia {
    capture: MediaCapture,
    resident: Resident<ForegroundMedia>,
}

#[cfg(test)]
impl CapturedMedia {
    pub(crate) fn media(&self) -> &ForegroundMedia {
        &self.resident.value
    }
}

/// An active permit covers one preflight, bounded render and all its scratch.
/// A resident permit lives until the final reader releases the window.
struct Reservation(&'static AtomicUsize);

impl Reservation {
    fn try_acquire(counter: &'static AtomicUsize, limit: usize) -> Option<Self> {
        counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                (used < limit).then_some(used + 1)
            })
            .ok()?;
        Some(Self(counter))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

// At capacity, reuse this session's slot only if every other reader has
// released it. Dispose of the previous value outside the workspace lock.
fn reserve_replacement<T>(
    slot: &mut Option<Arc<Resident<T>>>,
    counter: &'static AtomicUsize,
    limit: usize,
) -> Option<(Reservation, Option<T>)> {
    if let Some(permit) = Reservation::try_acquire(counter, limit) {
        return Some((permit, None));
    }
    match Arc::try_unwrap(slot.take()?) {
        Ok(Resident { value, permit }) => Some((permit, Some(value))),
        Err(shared) => {
            *slot = Some(shared);
            None
        }
    }
}

impl MediaCapture {
    pub(crate) fn capture(
        self,
        prepare: impl FnOnce() -> Option<ForegroundMedia>,
    ) -> Option<CapturedMedia> {
        let shared = self.shared.upgrade()?;
        let (permit, replaced) = {
            let mut state = shared.state();
            if state.revision != Some(self.revision) || state.document != self.document {
                return None;
            }
            reserve_replacement(
                &mut state.media,
                &RESIDENT_MEDIA_SNAPSHOTS,
                MEDIA_SNAPSHOT_SLOTS,
            )?
        };
        drop(replaced);
        let value = prepare()?;
        Some(CapturedMedia {
            capture: self,
            resident: Resident { value, permit },
        })
    }
}

#[derive(PartialEq, Eq)]
struct PlaybackOptions {
    sample_rate: u32,
    soundfont: PathBuf,
    resource_root: Option<PathBuf>,
    pre_roll: u64,
}

impl PlaybackOptions {
    fn from_input(input: &EagerInput) -> Self {
        Self {
            sample_rate: input.sample_rate,
            soundfont: input.soundfont.clone(),
            resource_root: input.resource_root.clone(),
            pre_roll: input.pre_roll_seconds.to_bits(),
        }
    }

    fn matches(&self, input: &EagerInput) -> bool {
        self.sample_rate == input.sample_rate
            && self.soundfont == input.soundfont
            && self.resource_root == input.resource_root
            && self.pre_roll == input.pre_roll_seconds.to_bits()
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }
}

impl State {
    fn paused(&self) -> bool {
        self.foreground != 0 || self.transport_active
    }

    fn cancel_active(&self) {
        if let Some(active) = &self.active {
            active.cancel.cancel();
        }
    }

    fn invalidate_intent(&mut self) -> Option<Job> {
        self.ticket = self.ticket.wrapping_add(1);
        self.cancel_active();
        self.pending.take()
    }

    fn resume_pending(&mut self) -> bool {
        if !self.paused()
            && let Some(pending) = &mut self.pending
        {
            pending.ready_at = Instant::now() + IDLE_DELAY;
            return true;
        }
        false
    }
}

impl EagerAuditions {
    /// Publish the revision that may submit intents or consume prepared audio.
    /// The render DAG can requalify existing PCM across a local edit.
    pub fn set_revision(&self, revision: u64) {
        let discarded = {
            let mut state = self.shared.state();
            if state.revision == Some(revision) {
                return;
            }
            state.revision = Some(revision);
            state.document = state.document.wrapping_add(1);
            state.invalidate_intent()
        };
        drop(discarded);
    }

    /// Close or replace the document, releasing its prepared audio.
    pub fn clear(&self) {
        let discarded = {
            let mut state = self.shared.state();
            state.revision = None;
            state.document = state.document.wrapping_add(1);
            (
                state.invalidate_intent(),
                state.ready.take(),
                state.media.take(),
            )
        };
        drop(discarded);
    }

    /// Cancel speculative work while retaining qualified audio for later reads.
    pub fn cancel(&self) {
        let discarded = self.shared.state().invalidate_intent();
        drop(discarded);
    }

    /// Arm one listening request to offer already-decoded foreground media.
    pub fn capture_ready_media(&self, revision: u64, cache: &mut RenderCache) {
        let state = self.shared.state();
        if state.revision == Some(revision) {
            cache.capture_foreground_media = Some(MediaCapture {
                shared: Arc::downgrade(&self.shared),
                revision,
                document: state.document,
            });
        }
    }

    /// Consume the foreground offer whether or not it still qualifies.
    pub fn remember_ready_media(&self, cache: &mut RenderCache) {
        let Some(CapturedMedia { capture, resident }) = cache.take_ready_foreground_media() else {
            return;
        };
        if !capture.shared.ptr_eq(&Arc::downgrade(&self.shared)) {
            return;
        }
        let mut state = self.shared.state();
        if state.revision != Some(capture.revision) || state.document != capture.document {
            return;
        }
        let replaced = state.media.replace(Arc::new(resident));
        drop(state);
        drop(replaced);
    }

    /// Suspend preparation during streaming and debounce after transport stops.
    pub fn set_transport_active(&self, active: bool) {
        let wake = {
            let mut state = self.shared.state();
            if state.transport_active == active {
                return;
            }
            state.transport_active = active;
            if active {
                state.cancel_active();
                false
            } else {
                state.resume_pending()
            }
        };
        if wake {
            self.shared.wake.notify_one();
        }
    }

    /// Give explicit rendering priority, including exact exports and cold misses.
    pub fn foreground(&self) -> EagerForeground {
        let mut state = self.shared.state();
        state.foreground += 1;
        state.cancel_active();
        EagerForeground {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Schedule an already-captured snapshot for an idle cursor.
    pub fn schedule(&self, input: EagerInput, cursor_sample: u64) -> bool {
        let intent = Intent::Known {
            cursor: cursor_sample,
            options: PlaybackOptions::from_input(&input),
        };
        self.enqueue(
            input.revision,
            intent,
            Snapshot::Master(Box::new(move || {
                Some((input, EagerTarget::Cursor(cursor_sample)))
            })),
        )
    }

    /// Schedule a stable cursor or range. The callback runs on the worker after debounce,
    /// and returns a snapshot only if the caller can still read that revision.
    /// Use the same intent key for duplicates within a revision. The three
    /// values let a client preserve its coordinate-space tag and both bounds.
    pub fn schedule_with(
        &self,
        revision: u64,
        intent: [u64; 3],
        snapshot: impl FnOnce() -> Option<(EagerInput, EagerTarget)> + Send + 'static,
    ) -> bool {
        self.enqueue(
            revision,
            Intent::Deferred(intent),
            Snapshot::Master(Box::new(snapshot)),
        )
    }

    /// Use the same debounce, global work permit and foreground cancellation
    /// for the private streaming graph. The client owns the stream and checks
    /// its document and focus under the publication lock.
    pub fn schedule_clip_stream(
        &self,
        revision: u64,
        clip: oc_dsl::authored::ClipId,
        prepare: impl FnOnce(&CancelToken) -> Result<(), EagerRefusal> + Send + 'static,
    ) -> bool {
        self.enqueue(
            revision,
            Intent::Stream(clip),
            Snapshot::Stream(Box::new(prepare)),
        )
    }

    fn enqueue(&self, revision: u64, intent: Intent, snapshot: Snapshot) -> bool {
        let (displaced, launch, wake) = {
            let mut state = self.shared.state();
            if state.revision != Some(revision) {
                return false;
            }
            if state
                .pending
                .as_ref()
                .is_some_and(|job| job.intent == intent)
                || state
                    .active
                    .as_ref()
                    .is_some_and(|job| job.intent == intent && !job.cancel.is_cancelled())
            {
                state.stats.coalesced += 1;
                return true;
            }
            state.cancel_active();
            state.ticket = state.ticket.wrapping_add(1);
            let ticket = state.ticket;
            let displaced = state.pending.replace(Job {
                revision,
                ticket,
                intent,
                ready_at: Instant::now() + IDLE_DELAY,
                snapshot,
            });
            state.stats.queued += 1;
            let launch = !state.worker_started;
            state.worker_started = true;
            (displaced, launch, !state.paused())
        };
        if wake {
            self.shared.wake.notify_one();
        }
        drop(displaced);
        if launch {
            let shared = Arc::clone(&self.shared);
            if let Err(error) = std::thread::Builder::new()
                .name("oc-eager-audition".into())
                .spawn(move || work(&shared))
            {
                let mut state = self.shared.state();
                state.worker_started = false;
                let discarded = state.pending.take();
                drop(state);
                drop(discarded);
                log::debug!("Could not start eager audition worker: {error}");
                return false;
            }
        }
        true
    }

    /// Borrow the retained projection for the current revision and rate.
    /// Reading audio still requires the usual range and resource checks.
    pub fn prepared_score(&self, revision: u64, sample_rate: u32) -> Option<Arc<Project>> {
        let state = self.shared.state.try_lock().ok()?;
        let ready = &state.ready.as_ref()?.value;
        if state.revision != Some(revision)
            || ready.revision != revision
            || ready.document != state.document
            || ready.options.sample_rate != sample_rate
        {
            return None;
        }
        let cache = ready.cache.try_lock().ok()?;
        cache.prepared_eager_score()
    }

    /// Read a qualifying disposable master window without waiting for the
    /// worker. Callers use the ordinary range path on a miss.
    pub fn try_read(
        &self,
        input: &EagerInput,
        request: &RangeRenderRequest,
    ) -> Option<RangeRenderOutput> {
        if !admit::can_read(input, request) {
            return None;
        }
        let _reader = self.shared.reader.try_lock().ok()?;
        let (document, ready) = {
            let state = self.shared.state.try_lock().ok()?;
            if state.revision != Some(input.revision) {
                return None;
            }
            (state.document, Arc::clone(state.ready.as_ref()?))
        };
        let output = ready.value.probe(document, input, request)?;
        let state = self.shared.state.try_lock().ok()?;
        if state.document != document || state.revision != Some(input.revision) {
            return None;
        }
        self.shared.hits.fetch_add(1, Ordering::Relaxed);
        Some(output)
    }

    /// Counters for observing preparation and usable foreground hits.
    pub fn stats(&self) -> EagerStats {
        EagerStats {
            hits: self.shared.hits.load(Ordering::Relaxed),
            ..self.shared.state().stats
        }
    }
}

impl Drop for EagerAuditions {
    fn drop(&mut self) {
        let discarded = {
            let mut state = self.shared.state();
            state.shutdown = true;
            (
                state.invalidate_intent(),
                state.ready.take(),
                state.media.take(),
            )
        };
        self.shared.wake.notify_one();
        drop(discarded);
    }
}

impl Drop for EagerForeground {
    fn drop(&mut self) {
        let wake = {
            let mut state = self.shared.state();
            state.foreground -= 1;
            state.resume_pending()
        };
        if wake {
            self.shared.wake.notify_one();
        }
    }
}

impl Ready {
    fn accepts_score(&self, document: u64, input: &EagerInput, cache: &RenderCache) -> bool {
        // Across document generations only a fresh projection may qualify
        // through the dependency witness. An old borrowed score cannot.
        self.document == document
            || !cache
                .prepared_eager_score()
                .is_some_and(|score| Arc::ptr_eq(&input.project, &score))
    }

    fn probe(
        &self,
        document: u64,
        input: &EagerInput,
        request: &RangeRenderRequest,
    ) -> Option<RangeRenderOutput> {
        self.options.matches(input).then_some(())?;
        let cache = self.cache.try_lock().ok()?;
        self.accepts_score(document, input, &cache).then_some(())?;
        cache
            .probe_audition_range(&input.project, &input.soundfont, input.sample_rate, request)
            .ok()?
    }

    fn covers(&self, document: u64, input: &EagerInput, request: &RangeRenderRequest) -> bool {
        self.options.matches(input)
            && self.cache.try_lock().is_ok_and(|cache| {
                self.accepts_score(document, input, &cache)
                    && cache
                        .has_cached_audition_range(
                            &input.project,
                            &input.soundfont,
                            input.sample_rate,
                            request,
                        )
                        .unwrap_or(false)
            })
    }
}

fn next_job(shared: &Shared) -> Option<Work> {
    let mut state = shared.state();
    loop {
        if state.shutdown {
            return None;
        }
        if !state.paused()
            && let Some(job) = &state.pending
        {
            let delay = job.ready_at.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                let Job {
                    revision,
                    ticket,
                    intent,
                    snapshot,
                    ..
                } = state.pending.take().expect("job under state lock");
                let cancel = CancelToken::new();
                // The ticket owns publication. Move the key into the active slot
                // so repeat gestures can coalesce while snapshot or render runs.
                state.active = Some(Active {
                    intent,
                    cancel: cancel.clone(),
                });
                state.stats.started += 1;
                return Some(Work {
                    revision,
                    ticket,
                    cancel,
                    snapshot,
                });
            }
            (state, _) = shared
                .wake
                .wait_timeout(state, delay)
                .unwrap_or_else(|err| err.into_inner());
        } else {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(|err| err.into_inner());
        }
    }
}

enum Completion {
    Prepared(Box<Ready>),
    Covered,
    Stream,
    Refused(EagerRefusal),
}

fn work(shared: &Shared) {
    while let Some(Work {
        revision,
        ticket,
        snapshot,
        cancel,
    }) = next_job(shared)
    {
        // The freshly rendered result still belongs to the active budget until
        // the latest ticket publishes it or has released its scratch.
        let active = Reservation::try_acquire(&ACTIVE_RENDERS, 1);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if active.is_none() {
                return Completion::Refused(EagerRefusal::Busy);
            }
            if cancel.is_cancelled() {
                return Completion::Refused(EagerRefusal::Snapshot);
            }
            let snapshot = match snapshot {
                Snapshot::Stream(stream) => {
                    return match stream(&cancel) {
                        Ok(()) => Completion::Stream,
                        Err(reason) => Completion::Refused(reason),
                    };
                }
                Snapshot::Master(snapshot) => snapshot,
            };
            match snapshot() {
                Some((input, target)) if input.revision == revision && !cancel.is_cancelled() => {
                    prepare(shared, &input, target, &cancel)
                }
                _ => Completion::Refused(EagerRefusal::Snapshot),
            }
        }))
        .unwrap_or_else(|_| {
            log::error!("Eager audition preparation panicked");
            Completion::Refused(EagerRefusal::Panicked)
        });
        let mut state = shared.state();
        state.active = None;
        if cancel.is_cancelled() || state.ticket != ticket || state.paused() || state.shutdown {
            state.stats.cancelled += 1;
            drop(state);
            drop(outcome);
            drop(active);
            shared.wake.notify_all();
            continue;
        }
        match outcome {
            Completion::Prepared(ready) => {
                let Some((permit, retired)) =
                    reserve_replacement(&mut state.ready, &RESIDENT_WINDOWS, RESIDENT_SLOTS)
                else {
                    state.stats.refused += 1;
                    state.stats.last_refusal = Some(EagerRefusal::Retention);
                    drop(state);
                    drop(ready);
                    drop(active);
                    shared.wake.notify_all();
                    continue;
                };
                let replaced = state.ready.replace(Arc::new(Resident {
                    value: *ready,
                    permit,
                }));
                state.stats.published += 1;
                drop(state);
                drop(replaced);
                drop(retired);
            }
            Completion::Stream => {
                state.stats.streams_prepared += 1;
                drop(state);
            }
            Completion::Covered => {
                state.stats.coalesced += 1;
                drop(state);
            }
            Completion::Refused(reason) => {
                state.stats.refused += 1;
                state.stats.last_refusal = Some(reason);
                drop(state);
                log::debug!("Eager audition declined: {reason:?}");
            }
        }
        drop(active);
        shared.wake.notify_all();
    }
}

fn prepare(
    shared: &Shared,
    input: &EagerInput,
    target: EagerTarget,
    cancel: &CancelToken,
) -> Completion {
    let Some(request) = admit::window(input.sample_rate, target) else {
        return Completion::Refused(EagerRefusal::Window);
    };
    if cancel.is_cancelled() || !admit::project(input) || cancel.is_cancelled() {
        return Completion::Refused(EagerRefusal::Score);
    }
    let (document, cached) = {
        let state = shared.state();
        (state.document, state.ready.clone())
    };
    if cached.is_some_and(|ready| ready.value.covers(document, input, &request)) {
        return Completion::Covered;
    }
    let foreground_media = shared.state().media.clone();
    let Some(media) = EagerMedia::try_ready(
        &input.project,
        &input.soundfont,
        input.resource_root.as_deref(),
        input.sample_rate,
        foreground_media.as_ref().map(|media| &media.value),
    ) else {
        return Completion::Refused(EagerRefusal::Media);
    };
    let Some(trims) = crate::loudness::EagerTrims::prepare(&input.project, cancel) else {
        return Completion::Refused(EagerRefusal::Calibration);
    };

    let mut cache = RenderCache::new();
    cache.set_worker_options(RenderWorkerOptions::new(RENDER_WORKERS));
    cache.set_resource_root(input.resource_root.clone());
    cache.set_post_fx_snapshot_budget(0);
    cache.set_cancel_token(cancel.clone());
    cache.set_eager_pcm_budget(admit::PCM_BYTES);
    cache.set_eager_trims(trims);
    cache.set_eager_media(media);
    if let Err(error) = cache.render_audition_range(
        &input.project,
        &input.soundfont,
        input.sample_rate,
        &mut HashMap::new(),
        request,
    ) {
        log::debug!("Bounded eager audition render declined: {error}");
        return Completion::Refused(EagerRefusal::Render);
    }
    if cancel.is_cancelled() || !cache.retain_eager_audition(RESIDENT_BYTES) {
        return Completion::Refused(EagerRefusal::Retention);
    }
    cache.clear_render_controls();
    Completion::Prepared(Box::new(Ready {
        revision: input.revision,
        document,
        options: PlaybackOptions::from_input(input),
        cache: Mutex::new(cache),
    }))
}
