//! Per-patch loudness normalisation for OpenSynth.
//!
//! A patch is measured once, through its resolved preset and its effect chain,
//! on a fixed figure at 48 kHz. The measurement becomes a trim that every
//! render path applies to the instrument's master gain, so the same preset
//! plays at the same level in an offline render, in streaming playback and in
//! the preset browser. The document keeps the level the operator wrote;
//! `output.gain` is never rewritten.
//!
//! The trim is a property of the preset's content: its source, plugin,
//! program, file, full parameter list and effect chain. Two patches that share
//! parameters but differ by an effect are measured separately.

use oc_dsl::ast::{BaseDuration, Duration, NoteEvent, ParamValue, Pitch, PresetDef, Project};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use md5::{Digest, Md5};

pub use crate::preset::PROBE_RATE;
use crate::render_parallel::RenderWorkerOptions;
use crate::sf2::MAX_SF3_PREPARATION_WORKERS;

/// Loudness the law holds a patch near, in dBFS RMS.
///
/// The factory bank's 62 patches measure -23.82 dBFS RMS at the median on this
/// probe, so most of them keep the level they already have and only the
/// outliers move.
pub const REFERENCE_RMS_DB: f64 = -23.8;
/// Largest correction in either direction. A near-silent patch is reported,
/// not amplified into hiss.
pub const MAX_TRIM_DB: f64 = 12.0;
/// Engine-owned parameter that carries the trim into `load_project_patch`.
///
/// A preset that names this parameter pins its own trim and is not measured.
pub const TRIM_PARAM: &str = oc_synth::synth::LOUDNESS_TRIM_PARAM;
/// The probe figure: the audition's shape, six ascending eighths.
const FIGURE: [(u8, u8); 6] = [
    (60, 100),
    (62, 92),
    (64, 96),
    (67, 100),
    (69, 92),
    (72, 104),
];
/// One step is an eighth note; the figure spans three quarters.
const STEP_QUARTERS: f64 = 0.5;
const PROBE_TEMPO: f64 = 140.0;
/// Below this cutoff the figure drops two octaves, between the two constants one.
const LOW_CUTOFF_HZ: f64 = 500.0;
/// At or above this cutoff the figure stays where it is.
const MID_CUTOFF_HZ: f64 = 1_200.0;
const MAX_NATIVE_WARMUP_WORKERS: usize = 4;

type TrimKey = [u8; 16];
type TrimCache = Mutex<TrimEntries>;
static TRIMS: LazyLock<TrimCache> = LazyLock::new(TrimCache::default);

#[derive(Default)]
struct TrimEntries {
    entries: HashMap<TrimKey, Arc<OnceLock<Option<f64>>>>,
    // Only successful initializers enqueue their key, once their value is
    // visible to waiters. In-flight entries never enter the eviction order.
    completed: VecDeque<TrimKey>,
}

impl TrimEntries {
    fn retain_completed(&mut self, key: TrimKey) {
        if self.completed.len() == usize::from(TRIM_CACHE_SLOTS)
            && let Some(oldest) = self.completed.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.completed.push_back(key);
    }
}

// Bump for changes to the on-disk record format.
const TRIM_CACHE_VERSION: &str = "1";
const TRIM_CACHE_SLOTS: u16 = 512;
const TRIM_CACHE_WAYS: u16 = 4;
const TRIM_CACHE_SETS: u16 = TRIM_CACHE_SLOTS / TRIM_CACHE_WAYS;
static TRIM_SET_WRITERS: [Mutex<()>; TRIM_CACHE_SETS as usize] =
    [const { Mutex::new(()) }; TRIM_CACHE_SETS as usize];

/// Trim in dB that the preset's instrument applies to its master gain.
///
/// Look up the preset's trim or render its probe on a cache miss.
/// A preset that is not OpenSynth is left alone.
pub fn trim_db(preset: &PresetDef) -> f64 {
    trim_db_at(preset, None)
}

/// Read a completed in-process calibration without waiting for a probe or
/// reading the disk cache. Live keys use this on the latency-sensitive path.
pub fn ready_native_trim(preset: &PresetDef) -> Option<f64> {
    if !can_prepare_in_parallel(preset) {
        return None;
    }
    ready_trim(preset_key(preset))
}

fn ready_trim(key: TrimKey) -> Option<f64> {
    TRIMS
        .try_lock()
        .ok()?
        .entries
        .get(&key)?
        .get()
        .copied()
        .flatten()
}

/// Return the identity of an eligible native calibration that might need work.
/// A busy cache admits the candidate to the bounded queue. The render path
/// checks ownership again before it starts a probe.
pub fn pending_native_trim_key(preset: &PresetDef) -> Option<[u8; 16]> {
    pending_native_trim_key_in(&TRIMS, preset)
}

fn pending_native_trim_key_in(cache: &TrimCache, preset: &PresetDef) -> Option<TrimKey> {
    if !can_prepare_in_parallel(preset) {
        return None;
    }
    let key = preset_key(preset);
    let claimed = cache
        .try_lock()
        .is_ok_and(|cache| cache.entries.contains_key(&key));
    (!claimed).then_some(key)
}

fn trim_db_at(preset: &PresetDef, resource_root: Option<&Path>) -> f64 {
    if preset.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
        return 0.0;
    }
    // A patch document can reference mutable files or a library directory.
    // Its authored fields alone do not identify the measured audio.
    if uses_external_assets(preset) {
        return resolve_trim(preset, resource_root, None).unwrap_or(0.0);
    }
    let key = preset_key(preset);
    memoized_trim(&TRIMS, key, || {
        let disk = can_prepare_in_parallel(preset)
            .then(trim_cache_dir)
            .flatten()
            .map(|dir| (dir, key));
        resolve_trim(preset, resource_root, disk)
    })
    .unwrap_or(0.0)
}

fn memoized_trim(
    cache: &TrimCache,
    key: TrimKey,
    calculate: impl FnOnce() -> Option<f64>,
) -> Option<f64> {
    let entry = cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entries
        .entry(key)
        .or_default()
        .clone();
    // Independent presets can render in parallel. A second request for this
    // preset waits on its own result without holding the map lock.
    let mut initialized = false;
    let result = *entry.get_or_init(|| {
        initialized = true;
        calculate()
    });
    if result.is_none() {
        let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
        if cache
            .entries
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &entry))
        {
            cache.entries.remove(&key);
        }
    } else if initialized {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain_completed(key);
    }
    result
}

fn resolve_trim(
    preset: &PresetDef,
    resource_root: Option<&Path>,
    disk: Option<(PathBuf, TrimKey)>,
) -> Option<f64> {
    let trim = if let Some(trim) = disk.as_ref().and_then(|(dir, key)| read_trim(dir, *key)) {
        trim
    } else {
        let rms_db = measure_preset(preset, resource_root)?;
        let trim = trim_from_rms(rms_db);
        if let Some((dir, key)) = disk.as_ref() {
            write_trim(dir, *key, trim);
        }
        log::debug!(
            "[loudness] preset '{}' measured {rms_db:.2} dBFS RMS, trim {trim:+.2} dB",
            preset.name
        );
        trim
    };
    Some(trim)
}

fn trim_cache_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OCP_PRESET_TRIM_CACHE_DIR") {
        return Some(PathBuf::from(path));
    }
    // Development builds can change DSP without changing the app version.
    if cfg!(debug_assertions) || oc_audio::private_fs::running_under_test() {
        return None;
    }
    let media_dir = crate::media_cache::default_cache_dir()?;
    Some(media_dir.parent()?.join("preset-trims"))
}

fn primary_trim_slot(key: TrimKey) -> u16 {
    u16::from_le_bytes([key[0], key[1]]) % TRIM_CACHE_SLOTS
}

fn trim_slot(dir: &Path, key: TrimKey, way: u16) -> PathBuf {
    // Way zero retains the direct slot, so an existing record remains readable.
    let slot = (primary_trim_slot(key) + way * TRIM_CACHE_SETS) % TRIM_CACHE_SLOTS;
    dir.join(format!("{slot:03x}.trim"))
}

fn read_trim_entry(path: &Path) -> Option<(TrimKey, f64)> {
    let mut entry = [0; 24];
    let mut file = oc_audio::bounded_file::open_regular_no_follow(path).ok()?;
    file.read_exact(&mut entry).ok()?;
    if file.read(&mut [0]).ok()? != 0 {
        return None;
    }
    let key = entry[..16].try_into().ok()?;
    let trim = f64::from_le_bytes(entry[16..].try_into().ok()?);
    valid_trim(trim).then_some((key, trim))
}

fn valid_trim(trim: f64) -> bool {
    trim.is_finite() && trim.abs() <= MAX_TRIM_DB
}

fn read_trim(dir: &Path, key: TrimKey) -> Option<f64> {
    (0..TRIM_CACHE_WAYS).find_map(|way| {
        let (stored, trim) = read_trim_entry(&trim_slot(dir, key, way))?;
        (stored == key).then_some(trim)
    })
}

fn write_trim(dir: &Path, key: TrimKey, trim: f64) {
    if !valid_trim(trim) {
        return;
    }
    let mut entry = [0; 24];
    entry[..16].copy_from_slice(&key);
    entry[16..].copy_from_slice(&trim.to_le_bytes());
    // Only the short publication step takes the set's writer lock. Readers
    // and other processes see complete records through the atomic rename.
    let primary = trim_slot(dir, key, 0);
    let _ = oc_audio::private_fs::write_atomic_with_publish(&primary, &entry, |staged, _| {
        let set = usize::from(primary_trim_slot(key) % TRIM_CACHE_SETS);
        let _writer = TRIM_SET_WRITERS[set]
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut available = None;
        for way in 0..TRIM_CACHE_WAYS {
            let path = trim_slot(dir, key, way);
            match read_trim_entry(&path) {
                Some((stored, _)) if stored == key => return std::fs::remove_file(staged),
                Some(_) => {}
                None => {
                    available.get_or_insert(path);
                }
            }
        }
        // Only a full set needs a replacement. Use a different part of the
        // key to distribute evictions among keys that share the same set.
        let victim = available.unwrap_or_else(|| {
            let way = u16::from(key[2]) % TRIM_CACHE_WAYS;
            trim_slot(dir, key, way)
        });
        std::fs::rename(staged, victim)
    });
}

fn uses_external_assets(preset: &PresetDef) -> bool {
    preset.file.is_some()
        || preset.params.iter().any(|(key, _)| {
            matches!(
                key.as_str(),
                "open_synth_state_file" | "wavetable.file" | "serum_file" | "serum_root"
            )
        })
}

/// Warm independent native patches before the streaming graph needs them.
pub fn prepare_parallel<'a>(presets: impl IntoIterator<Item = &'a PresetDef>) {
    prepare_parallel_with_options(presets, RenderWorkerOptions::default());
}

/// Warm patches using the same worker snapshot as the owning render request.
pub fn prepare_parallel_with_options<'a>(
    presets: impl IntoIterator<Item = &'a PresetDef>,
    worker_options: RenderWorkerOptions,
) {
    NativeTrimWarmup::new(presets, worker_options).prepare();
}

/// Pending native trim work for one streaming graph build.
pub struct NativeTrimWarmup<'a> {
    queue: TrimQueue<'a>,
    workers: usize,
}

impl<'a> NativeTrimWarmup<'a> {
    /// Collect eligible, distinct native presets whose trims still need owners.
    pub fn new(
        presets: impl IntoIterator<Item = &'a PresetDef>,
        worker_options: RenderWorkerOptions,
    ) -> Self {
        Self::from_queue(TrimQueue::new(presets), worker_options)
    }

    fn from_queue(queue: TrimQueue<'a>, worker_options: RenderWorkerOptions) -> Self {
        let workers = worker_options
            .workers()
            .min(MAX_NATIVE_WARMUP_WORKERS)
            .min(queue.pending.len());
        Self { queue, workers }
    }

    /// Whether there are at least two pending native probes to warm while
    /// building lanes. The caller checks SF3 budget separately.
    pub fn can_overlap(&self) -> bool {
        self.workers >= 2
    }

    /// Complete the plan using the request's native warmup budget.
    pub fn prepare(mut self) {
        if !self.can_overlap() {
            return;
        }
        self.queue.prioritize_warmup(self.workers);
        std::thread::scope(|scope| {
            for _ in 0..self.workers {
                scope.spawn(|| self.queue.prepare(None));
            }
        });
    }
}

/// Whether the render budget can cover full native warmup and SF3
/// preparation concurrently.
pub fn streaming_sf3_overlap_available(options: RenderWorkerOptions) -> bool {
    options.workers() >= MAX_NATIVE_WARMUP_WORKERS + MAX_SF3_PREPARATION_WORKERS
}

/// Use the same calibration identity and eligibility for live and offline
/// preparation. Offline jobs keep the caller's priority order. A worker can
/// start rendering as soon as all remaining probes have owners.
#[derive(Default)]
pub(crate) struct TrimQueue<'a> {
    pending: Vec<&'a PresetDef>,
    next: AtomicUsize,
    repeated: bool,
}

/// A placement owns its own preset copy. Match the probes already assigned
/// to workers by the same identity that guards their shared result.
pub(crate) struct ConcurrentProbes<'a> {
    pub(crate) presets: Vec<&'a PresetDef>,
    keys: HashSet<TrimKey>,
}

impl ConcurrentProbes<'_> {
    pub(crate) fn pending(&self, preset: &PresetDef) -> bool {
        if self.keys.is_empty() {
            return false;
        }
        let key = preset_key(preset);
        self.keys.contains(&key) && ready_trim(key).is_none()
    }
}

impl<'a> TrimQueue<'a> {
    pub(crate) fn new(presets: impl IntoIterator<Item = &'a PresetDef>) -> Self {
        Self::new_in(&TRIMS, presets)
    }

    fn new_in(cache: &TrimCache, presets: impl IntoIterator<Item = &'a PresetDef>) -> Self {
        let mut keys = HashSet::new();
        let mut queue = Self::default();
        for preset in presets.into_iter().filter(|p| can_prepare_in_parallel(p)) {
            let key = preset_key(preset);
            if cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .contains_key(&key)
            {
                continue;
            }
            if !keys.insert(key) {
                queue.repeated = true;
            } else {
                queue.pending.push(preset);
            }
        }
        queue
    }

    fn prioritize_warmup(&mut self, workers: usize) {
        if workers >= 2 && self.pending.len() > workers {
            self.pending
                .sort_by_cached_key(|preset| std::cmp::Reverse(probe_work(preset)));
        }
    }

    /// Leading unique probes can run alongside their voices. Leave at
    /// least half the team available for rendering, even when two shorter
    /// placements happen to use the same preset. Claim this prefix before
    /// the workers share the remaining probes.
    pub(crate) fn concurrent_probes(&mut self, workers: usize) -> ConcurrentProbes<'a> {
        let count = self.pending.len().min(workers / 2);
        *self.next.get_mut() = count;
        let presets = &self.pending[..count];
        ConcurrentProbes {
            presets: presets.to_vec(),
            keys: presets.iter().map(|p| preset_key(p)).collect(),
        }
    }

    /// Independent one-off jobs can measure their own gain without waiting
    /// for another track. A single cold key cannot be split across workers.
    pub(crate) fn can_overlap_repeats(&self) -> bool {
        self.repeated && self.pending.len() > 1
    }

    // Cancellation prevents new claims. A measurement already in flight
    // finishes normally so another renderer can use the same result.
    fn claim(&self, cancel: Option<&crate::render_cancel::CancelToken>) -> Option<&'a PresetDef> {
        if crate::render_cancel::stopped(cancel) {
            return None;
        }
        self.pending
            .get(self.next.fetch_add(1, Ordering::Relaxed))
            .copied()
    }

    pub(crate) fn prepare(&self, cancel: Option<&crate::render_cancel::CancelToken>) {
        while let Some(preset) = self.claim(cancel) {
            trim_db(preset);
        }
    }
}

// Estimate oscillator lane time for the fixed probe. The release matters
// because a note continues to use the oscillator lanes after its gate ends.
fn probe_work(preset: &PresetDef) -> u64 {
    let note_seconds = STEP_QUARTERS * 60.0 / PROBE_TEMPO;
    (oc_synth::synth::SynthPatch::estimate_oscillator_work(&preset.params, note_seconds)
        * 1_000_000.0) as u64
}

/// Trims prepared for one disposable audition. Cold probes neither claim a
/// shared entry nor write a disk record, so foreground never waits on them.
pub(crate) struct EagerTrims(HashMap<TrimKey, f64>);

impl EagerTrims {
    pub(crate) fn prepare(
        project: &Project,
        cancel: &crate::render_cancel::CancelToken,
    ) -> Option<Self> {
        // `probe_work` measures oscillator-lane seconds on the fixed figure.
        // Charge the distinct cold patch set before running any of its probes.
        const MAX_WORK: u64 = 96_000_000;
        let mut used = HashSet::new();
        crate::source_lanes::visit_instrument_presets(project, |_, name| {
            used.insert(name.to_owned());
        });
        let mut requested = HashSet::new();
        let mut trims = HashMap::new();
        let mut cold = Vec::new();
        let mut remaining = MAX_WORK;
        for preset in &project.presets {
            if cancel.is_cancelled() {
                return None;
            }
            if !used.contains(&preset.name) || !can_prepare_in_parallel(preset) {
                continue;
            }
            let key = preset_key(preset);
            if !requested.insert(key) {
                continue;
            }
            if let Some(trim) = ready_trim(key) {
                trims.insert(key, trim);
            } else {
                remaining = remaining.checked_sub(probe_work(preset))?;
                cold.push((key, preset));
            }
        }
        for (key, preset) in cold {
            if cancel.is_cancelled() {
                return None;
            }
            let probe = probe_buffer_cancellable(preset, true, None, Some(cancel));
            let trim = probe
                .as_deref()
                .and_then(rms_dbfs)
                .map_or(0.0, trim_from_rms);
            trims.insert(key, trim);
        }
        (!cancel.is_cancelled()).then_some(Self(trims))
    }

    pub(crate) fn get(&self, preset: &PresetDef) -> Option<f64> {
        self.0.get(&preset_key(preset)).copied()
    }
}

/// Whether the native probe can run without a project directory or hosted code.
pub fn can_prepare_in_parallel(preset: &PresetDef) -> bool {
    let has_text_parameter =
        |(_, value): &(String, ParamValue)| matches!(value, ParamValue::String(_));
    preset.source.as_deref() == Some("builtin")
        && preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID)
        && !uses_external_assets(preset)
        && preset.patch.is_none()
        && !preset.params.iter().any(|(key, _)| key == TRIM_PARAM)
        && !preset.params.iter().any(has_text_parameter)
        && preset.effects.iter().all(|effect| {
            effect.effect_type.device_id().is_some()
                && !effect.params.iter().any(has_text_parameter)
        })
}

/// The law itself: hold `rms_db` at [`REFERENCE_RMS_DB`], clamped.
pub fn trim_from_rms(rms_db: f64) -> f64 {
    if !rms_db.is_finite() {
        return 0.0;
    }
    (REFERENCE_RMS_DB - rms_db).clamp(-MAX_TRIM_DB, MAX_TRIM_DB)
}

/// Append the trim to a built-in track's parameters, where every instrument
/// path reads it. A preset that names the trim itself keeps the level it pins,
/// which is how a fixture can compare patches at their authored level.
pub(crate) fn append_trim(
    params: &mut Vec<(String, ParamValue)>,
    preset: &PresetDef,
    resource_root: Option<&Path>,
) {
    if params.iter().any(|(key, _)| key == TRIM_PARAM) {
        return;
    }
    let trim = trim_db_at(preset, resource_root);
    if trim != 0.0 {
        params.push((TRIM_PARAM.to_owned(), ParamValue::Number(trim)));
    }
}

/// Integrated RMS of the preset on the fixed figure, in dBFS.
///
/// The preset is rendered through a one-track project of its own, so its
/// effect chain takes part in the measurement exactly as it takes part in a
/// real render. The probe pins the trim at zero on its own copy, so this
/// measurement is always the patch's raw level.
fn measure_preset(preset: &PresetDef, resource_root: Option<&Path>) -> Option<f64> {
    rms_dbfs(&probe_buffer_at(preset, true, resource_root)?)
}

#[cfg(test)]
fn probe_buffer(preset: &PresetDef, untrimmed: bool) -> Option<Vec<f32>> {
    probe_buffer_at(preset, untrimmed, None)
}

/// Render the probe figure with or without the law applied.
fn probe_buffer_at(
    preset: &PresetDef,
    untrimmed: bool,
    resource_root: Option<&Path>,
) -> Option<Vec<f32>> {
    probe_buffer_cancellable(preset, untrimmed, resource_root, None)
}

fn probe_buffer_cancellable(
    preset: &PresetDef,
    untrimmed: bool,
    resource_root: Option<&Path>,
    cancel: Option<&crate::render_cancel::CancelToken>,
) -> Option<Vec<f32>> {
    let probe = probe_project(preset, untrimmed).ok()?;
    crate::render::render_to_buffer_per_track_with_cancel(
        &probe,
        Path::new(""),
        PROBE_RATE,
        resource_root,
        cancel,
    )
    .ok()
}

/// One-track project that plays the fixed figure on a copy of `preset`.
///
/// The figure moves down for a low-cutoff patch: a sub-bass preset that is
/// probed two octaves above its own cutoff reports the filter, not the
/// patch's level.
fn probe_project(preset: &PresetDef, untrimmed: bool) -> Result<Project, String> {
    let register = register_offset(preset);
    let mut probe = Project::single_phrase(
        "probe",
        oc_dsl::ast::InstrumentPath::new("synth", "lead_square"),
        "figure",
        1,
        2,
        figure_events(register),
    );
    probe.properties.tempo = PROBE_TEMPO;
    let mut probe_preset = preset.clone();
    if untrimmed {
        probe_preset
            .params
            .push((TRIM_PARAM.to_owned(), ParamValue::Number(0.0)));
    }
    probe.presets = vec![probe_preset];
    probe.tracks[0].preset = Some(preset.name.clone());
    Ok(probe)
}

/// Octaves the figure moves down for a dark patch, following its own filter.
fn register_offset(preset: &PresetDef) -> i16 {
    let cutoff = preset
        .params
        .iter()
        .find_map(|(key, value)| match (key.as_str(), value) {
            ("filter.cutoff", ParamValue::Number(hz)) => Some(*hz),
            _ => None,
        });
    match cutoff {
        Some(hz) if hz < LOW_CUTOFF_HZ => -24,
        Some(hz) if hz < MID_CUTOFF_HZ => -12,
        _ => 0,
    }
}

/// The six figure notes as phrase events, transposed by `semitones`.
fn figure_events(semitones: i16) -> Vec<NoteEvent> {
    FIGURE
        .iter()
        .enumerate()
        .map(|(index, &(note, velocity))| NoteEvent {
            start_beat: index as f64 * STEP_QUARTERS,
            explicit_position: false,
            position: None,
            pitch: Pitch::from_midi((i32::from(note) + i32::from(semitones)).clamp(0, 127) as u8)
                .expect("audition transposition is clamped to seven-bit MIDI"),
            duration: Duration {
                exact: None,
                base: BaseDuration::Eighth,
                dots: 0,
                triplet: false,
                tuplet: None,
                ties: Vec::new(),
            },
            dynamics: None,
            velocity: Some(velocity),
            channel: None,
            articulation: None,
            vibrato: None,
            expression: None,
            pitch_bend: None,
            muted: false,
            grace: false,
            text: None,
            modifiers: Vec::new(),
        })
        .collect()
}

fn rms_dbfs(buffer: &[f32]) -> Option<f64> {
    if buffer.is_empty() {
        return None;
    }
    let power = buffer.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / buffer.len() as f64;
    (power > 0.0).then(|| 10.0 * power.log10())
}

/// The authoritative calibration identity without measuring or loading a patch.
/// Render plans use the same identity as the trim owner, including preset FX.
pub(crate) fn normalization_identity(preset: &PresetDef) -> [u8; 16] {
    preset_key(preset)
}

/// Content digest of a preset: every field that can move its level, and
/// nothing else. The name and `extends` are browsing or resolution identity,
/// so two projects that carry the same patch share one measurement.
fn preset_key(preset: &PresetDef) -> TrimKey {
    fn text(hash: &mut Md5, value: &str) {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    let mut hash = Md5::new();
    for version in [
        TRIM_CACHE_VERSION,
        env!("CARGO_PKG_VERSION"),
        env!("OC_PRESET_TRIM_BUILD"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        if cfg!(debug_assertions) {
            "dev"
        } else {
            "release"
        },
    ] {
        text(&mut hash, version);
    }
    for field in [
        preset.source.as_deref(),
        preset.plugin.as_deref(),
        preset.patch.as_deref(),
        preset.file.as_deref(),
    ] {
        text(&mut hash, field.unwrap_or(""));
    }
    text(&mut hash, &format!("{:?}", preset.program));
    text(&mut hash, &format!("{:?}", preset.root_note));
    hash.update((preset.params.len() as u64).to_le_bytes());
    for (key, value) in &preset.params {
        text(&mut hash, key);
        text(&mut hash, &format!("{value:?}"));
    }
    for effect in &preset.effects {
        text(&mut hash, &format!("{effect:?}"));
    }
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::PresetDef;

    fn preset(params: &str) -> PresetDef {
        let project = oc_dsl::parse(&format!(
            "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {{{params}}}\n"
        ))
        .expect("the fixture parses");
        project.presets[0].clone()
    }

    #[test]
    fn pending_native_trim_skips_claimed_and_completed_keys() {
        let preset = preset("output.gain: 0.03294718");
        let key = preset_key(&preset);
        let cache = TrimCache::default();
        assert_eq!(pending_native_trim_key_in(&cache, &preset), Some(key));

        let entry = Arc::new(OnceLock::new());
        let mut entries = cache.lock().unwrap();
        entries.entries.insert(key, Arc::clone(&entry));
        assert_eq!(pending_native_trim_key_in(&cache, &preset), Some(key));
        drop(entries);

        assert!(pending_native_trim_key_in(&cache, &preset).is_none());
        entry.set(Some(-2.5)).unwrap();
        assert!(pending_native_trim_key_in(&cache, &preset).is_none());
    }

    #[test]
    fn completed_trim_retention_is_bounded_in_completion_order() {
        let cache = TrimCache::default();
        let oldest = 0u128.to_le_bytes();
        let limit = u128::from(TRIM_CACHE_SLOTS);
        for index in 0..limit {
            memoized_trim(&cache, index.to_le_bytes(), || Some(0.0));
        }
        assert_eq!(
            memoized_trim(&cache, oldest, || panic!("cache hit rendered again")),
            Some(0.0)
        );
        memoized_trim(&cache, limit.to_le_bytes(), || Some(1.0));
        {
            let cache = cache.lock().unwrap();
            assert_eq!(cache.completed.len(), usize::from(TRIM_CACHE_SLOTS));
            assert_eq!(cache.entries.len(), usize::from(TRIM_CACHE_SLOTS));
            assert!(!cache.entries.contains_key(&oldest));
        }
        assert_eq!(memoized_trim(&cache, oldest, || Some(2.0)), Some(2.0));
        assert_eq!(
            cache.lock().unwrap().entries.len(),
            usize::from(TRIM_CACHE_SLOTS)
        );
    }

    #[test]
    fn concurrent_calibration_reuses_the_same_probe_and_allows_independent_work() {
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let cache = TrimCache::default();
        let cache = &cache;
        let key = [1; 16];
        let (started, start) = channel();
        let (release, wait) = channel();
        let (independent, completed) = channel();
        std::thread::scope(|scope| {
            let first = scope.spawn(move || {
                memoized_trim(cache, key, || {
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    Some(-3.25)
                })
            });
            start.recv_timeout(Duration::from_secs(5)).unwrap();
            for index in 3..=u128::from(TRIM_CACHE_SLOTS) + 3 {
                memoized_trim(cache, index.to_le_bytes(), || Some(0.0));
            }
            {
                let cache = cache.lock().unwrap();
                assert_eq!(cache.entries.len(), usize::from(TRIM_CACHE_SLOTS) + 1);
                assert!(cache.entries[&key].get().is_none());
            }
            let repeated = scope
                .spawn(move || memoized_trim(cache, key, || panic!("the same probe ran twice")));
            scope.spawn(move || {
                independent
                    .send(memoized_trim(cache, [2; 16], || Some(2.5)))
                    .unwrap();
            });
            let other = completed.recv_timeout(Duration::from_secs(5));
            release.send(()).unwrap();
            assert_eq!(other.unwrap(), Some(2.5));
            assert_eq!(first.join().unwrap(), Some(-3.25));
            assert_eq!(repeated.join().unwrap(), Some(-3.25));
        });
    }

    #[test]
    fn failed_calibration_can_be_retried() {
        let cache = TrimCache::default();
        let key = [1; 16];
        assert_eq!(memoized_trim(&cache, key, || None), None);
        assert_eq!(memoized_trim(&cache, key, || Some(0.0)), Some(0.0));
        assert_eq!(
            memoized_trim(&cache, key, || panic!("trim was not cached")),
            Some(0.0)
        );
    }

    #[test]
    fn offline_probes_keep_priority_deduplicate_and_stop_before_claiming_more_work() {
        let first = preset("osc.a.level: 0.3011, output.gain: 0.273");
        let second = preset("osc.a.level: 0.8011, output.gain: 0.273");
        let mut renamed = first.clone();
        renamed.name = "copy".into();
        let pinned = preset("output.loudness_trim_db: 1");
        let queue = TrimQueue::new([&second, &renamed, &pinned, &first]);
        assert!(queue.can_overlap_repeats());
        assert_eq!(queue.pending, [&second, &renamed]);
        assert!(!TrimQueue::new([&first, &renamed]).can_overlap_repeats());
        assert!(!TrimQueue::new([&first, &second]).can_overlap_repeats());
        let cancel = crate::render_cancel::CancelToken::new();
        assert_eq!(queue.claim(Some(&cancel)), Some(&second));
        cancel.cancel();
        queue.prepare(Some(&cancel));
        assert_eq!(queue.next.load(Ordering::Relaxed), 1);
        let warm = preset("osc.a.level: 0.2211, output.gain: 0.173");
        trim_db(&warm);
        let queue = TrimQueue::new([&warm, &first, &second, &warm]);
        assert_eq!(queue.pending, [&first, &second]);
        assert!(!queue.can_overlap_repeats());
    }

    #[test]
    fn concurrent_probes_match_cloned_placements_but_only_for_assigned_keys() {
        let lead = preset("osc.a.level: 0.371521, output.gain: 0.153722");
        let mut copy = lead.clone();
        copy.name = "another placement".into();
        let pad = preset("osc.a.level: 0.519022, output.gain: 0.182911");
        let mut queue = TrimQueue::new([&lead, &copy, &pad]);
        let probes = queue.concurrent_probes(2);
        assert_eq!(probes.presets, [&lead]);
        assert!(probes.pending(&copy));
        assert!(!probes.pending(&pad));
        assert_eq!(queue.claim(None), Some(&pad));
    }

    #[test]
    fn native_warmup_prioritizes_competing_probes_and_keeps_ties_stable() {
        let light = preset("osc.b.level: 0, osc.b.unison: 7, amp.release: 0.12s");
        let wide = preset("osc.a.unison: 4, amp.release: 0.12s, output.gain: 0.53");
        let tied = preset("unison.voices: 4, amp.release: 0.12s, output.gain: 0.61");
        let long = preset("osc.b.level: 0.3, osc.b.unison: 2, amp.release: 1.6s");
        let mut duplicate = long.clone();
        duplicate.name = "duplicate".into();
        let presets = [&light, &wide, &long, &tied, &duplicate];
        let caller_order = [&light, &wide, &long, &tied];

        for workers in [1, caller_order.len()] {
            let mut queue = TrimQueue::new(presets);
            queue.prioritize_warmup(workers);
            assert_eq!(queue.pending, caller_order);
        }

        let mut queue = TrimQueue::new(presets);
        queue.prioritize_warmup(2);
        assert_eq!(queue.pending, [&long, &wide, &tied, &light]);
        let cancel = crate::render_cancel::CancelToken::new();
        assert_eq!(queue.claim(Some(&cancel)), Some(&long));
        cancel.cancel();
        assert_eq!(queue.claim(Some(&cancel)), None);
        assert_eq!(queue.next.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn streaming_sf3_overlap_requires_capacity_for_both_worker_caps() {
        let threshold = MAX_NATIVE_WARMUP_WORKERS + MAX_SF3_PREPARATION_WORKERS;
        let budget =
            |workers| RenderWorkerOptions::new(std::num::NonZeroUsize::new(workers).unwrap());
        assert!(!streaming_sf3_overlap_available(budget(threshold - 1)));
        assert!(streaming_sf3_overlap_available(budget(threshold)));
    }

    #[test]
    fn native_trim_warmup_overlap_requires_distinct_pending_presets() {
        let cache = TrimCache::default();
        let first = preset("output.gain: 0.24");
        let mut duplicate = first.clone();
        duplicate.name = "same patch".into();
        let second = preset("output.gain: 0.32");
        let options = RenderWorkerOptions::new(std::num::NonZeroUsize::new(12).unwrap());

        let plan = |presets: &[&PresetDef]| {
            NativeTrimWarmup::from_queue(
                TrimQueue::new_in(&cache, presets.iter().copied()),
                options,
            )
            .can_overlap()
        };
        assert!(!plan(&[&first]));
        assert!(!plan(&[&first, &duplicate]));
        assert!(plan(&[&first, &duplicate, &second]));

        memoized_trim(&cache, preset_key(&first), || Some(-2.5));
        assert!(!plan(&[&first, &duplicate, &second]));
    }

    #[test]
    fn parallel_preparation_preserves_the_original_measurement() {
        let first = preset("osc.a.level: 0.113, output.gain: 0.47, amp.release: 0.08s");
        let second = preset("osc.a.level: 0.321, output.gain: 0.37, amp.release: 0.27s");
        let third = preset("osc.a.level: 0.521, output.gain: 0.39, amp.release: 1.1s");
        let asset = preset(r#"wavetable.file: "./user-table.wav""#);
        let pinned = preset("output.loudness_trim_db: 1");
        let mut hosted = first.clone();
        hosted.effects.push(oc_dsl::ast::Effect {
            label: None,
            effect_type: oc_dsl::ast::EffectType::Plugin("external.effect".into()),
            params: Vec::new(),
            bypass: false,
            sidechain_source: None,
        });
        assert!(can_prepare_in_parallel(&first));
        assert!(!can_prepare_in_parallel(&asset));
        assert!(!can_prepare_in_parallel(&pinned));
        assert!(!can_prepare_in_parallel(&hosted));
        let unique = [&first, &second, &third];
        let expected =
            unique.map(|preset| trim_from_rms(measure_preset(preset, None).unwrap()).to_bits());
        let keys = unique.map(preset_key);
        {
            let trims = TRIMS.lock().unwrap();
            assert!(keys.iter().all(|key| !trims.entries.contains_key(key)));
        }
        let workers = crate::render_parallel::RenderWorkerOptions::new(
            std::num::NonZeroUsize::new(2).unwrap(),
        );
        prepare_parallel_with_options(
            [&first, &second, &third, &first, &asset, &pinned, &hosted],
            workers,
        );
        let trims = TRIMS.lock().unwrap();
        let actual = keys.map(|key| {
            trims.entries[&key]
                .get()
                .copied()
                .flatten()
                .unwrap()
                .to_bits()
        });
        assert_eq!(actual, expected);
    }

    #[test]
    fn disk_trim_reuses_exact_bits_and_refuses_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let original = preset("osc.a.level: 0.423, output.gain: 0.17");
        let key = preset_key(&original);
        let measured = trim_from_rms(measure_preset(&original, None).unwrap());
        assert!(read_trim(dir.path(), key).is_none());
        // A single direct-slot record remains readable without migration.
        let path = trim_slot(dir.path(), key, 0);
        let mut record = [0; 24];
        record[..16].copy_from_slice(&key);
        record[16..].copy_from_slice(&measured.to_le_bytes());
        std::fs::write(&path, record).unwrap();
        let mut renamed = original.clone();
        renamed.name = "same sound".into();
        assert_eq!(
            read_trim(dir.path(), preset_key(&renamed))
                .unwrap()
                .to_bits(),
            measured.to_bits()
        );
        assert!(read_trim(dir.path(), preset_key(&preset("output.gain: 0.8"))).is_none());

        record[16..].copy_from_slice(&f64::NAN.to_le_bytes());
        std::fs::write(&path, record).unwrap();
        assert!(read_trim(dir.path(), key).is_none());
        record[16..].copy_from_slice(&(MAX_TRIM_DB + 1.0).to_le_bytes());
        std::fs::write(&path, record).unwrap();
        assert!(read_trim(dir.path(), key).is_none());
        record[16..].copy_from_slice(&measured.to_le_bytes());
        std::fs::write(&path, [record.as_slice(), &[0]].concat()).unwrap();
        assert!(read_trim(dir.path(), key).is_none());
        std::fs::write(&path, b"partial record").unwrap();
        assert!(read_trim(dir.path(), key).is_none());
        write_trim(dir.path(), key, measured);
        assert_eq!(
            read_trim(dir.path(), key).unwrap().to_bits(),
            measured.to_bits()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn disk_trim_collisions_coexist_until_the_set_fills() {
        let dir = tempfile::tempdir().unwrap();
        let key = |index: u16| {
            let mut key = [0; 16];
            key[2] = index as u8;
            key
        };
        let start = std::sync::Barrier::new(usize::from(TRIM_CACHE_WAYS));
        std::thread::scope(|scope| {
            for index in 0..TRIM_CACHE_WAYS {
                let path = dir.path();
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    write_trim(path, key(index), -f64::from(index));
                });
            }
        });
        for index in 0..TRIM_CACHE_WAYS {
            assert_eq!(
                read_trim(dir.path(), key(index)).unwrap().to_bits(),
                (-f64::from(index)).to_bits(),
            );
        }

        write_trim(dir.path(), key(TRIM_CACHE_WAYS), -8.5);
        assert_eq!(read_trim(dir.path(), key(TRIM_CACHE_WAYS)), Some(-8.5));
        assert_eq!(
            (0..TRIM_CACHE_WAYS)
                .filter(|&index| read_trim(dir.path(), key(index)).is_some())
                .count(),
            usize::from(TRIM_CACHE_WAYS - 1),
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            usize::from(TRIM_CACHE_WAYS),
        );
    }

    #[test]
    fn a_relative_patch_is_measured_again_after_its_file_changes() {
        use oc_synth::synth::{SynthPatch, document::PatchDocument};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("patch.json");
        let mut document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Probe fixture".into(),
            author: "OpenCompose".into(),
            category: "Test".into(),
            use_policy: "Fixture".into(),
            patch: SynthPatch {
                gain: 0.21,
                ..Default::default()
            },
        };
        let relative = preset(r#"open_synth_state_file: "patch.json""#);
        let mut absolute = relative.clone();
        absolute.params[0].1 = ParamValue::String(file.to_string_lossy().into_owned());
        let expected = |preset: &PresetDef| trim_from_rms(measure_preset(preset, None).unwrap());
        std::fs::write(&file, document.to_json().unwrap()).unwrap();
        let first = trim_db_at(&relative, Some(dir.path()));
        assert_eq!(first, expected(&absolute));
        assert_ne!(first, 0.0);
        assert_eq!(trim_db(&absolute), first);

        document.patch.gain = 0.8;
        std::fs::write(&file, document.to_json().unwrap()).unwrap();
        let replaced = trim_db_at(&relative, Some(dir.path()));
        assert_ne!(replaced, first);
        assert_eq!(replaced, expected(&absolute));
        assert_eq!(trim_db(&absolute), replaced);
    }

    #[test]
    fn a_patch_at_the_reference_is_left_at_unity() {
        assert_eq!(trim_from_rms(REFERENCE_RMS_DB), 0.0);
        assert_eq!(trim_from_rms(REFERENCE_RMS_DB + 4.0), -4.0);
        assert_eq!(trim_from_rms(REFERENCE_RMS_DB - 4.0), 4.0);
        assert_eq!(trim_from_rms(f64::NEG_INFINITY), 0.0);
        assert_eq!(trim_from_rms(REFERENCE_RMS_DB - 40.0), MAX_TRIM_DB);
        assert_eq!(trim_from_rms(REFERENCE_RMS_DB + 40.0), -MAX_TRIM_DB);
    }

    /// Two patches that differ only by their master gain are twelve decibels
    /// apart before the law and close after it. The gains stay below the
    /// master ceiling's knee, so the reading is the gain ratio and not the
    /// soft clip.
    #[test]
    fn two_patches_twelve_db_apart_land_within_three_db() {
        let loud = preset("osc.a.waveform: 1, osc.a.level: 0.9, output.gain: 0.5");
        let quiet = preset("osc.a.waveform: 1, osc.a.level: 0.9, output.gain: 0.125");
        let loud_rms = measure_preset(&loud, None).expect("the loud patch renders");
        let quiet_rms = measure_preset(&quiet, None).expect("the quiet patch renders");
        let raw_gap = loud_rms - quiet_rms;
        assert!(
            (raw_gap - 12.0).abs() < 1.0,
            "the fixtures are {raw_gap:.2} dB apart, not 12"
        );
        let loud_after = loud_rms + trim_db(&loud);
        let quiet_after = quiet_rms + trim_db(&quiet);
        assert!(
            (loud_after - quiet_after).abs() <= 3.0,
            "after normalisation the patches are {:.2} dB apart",
            loud_after - quiet_after
        );
    }

    /// The cache is keyed on the whole preset, effect chain included. Both
    /// copies carry the same name, so only the effect chain separates them.
    #[test]
    fn a_duplicate_preset_with_another_effect_chain_gets_its_own_trim() {
        let plain = preset("osc.a.waveform: 1, osc.a.level: 0.9, output.gain: 1.0");
        let softened = {
            let project = oc_dsl::parse(
                "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {osc.a.waveform: 1, osc.a.level: 0.9, output.gain: 1.0}\n  effects:\n    - gain: factor=0.5\n",
            )
            .expect("the fixture parses");
            project.presets[0].clone()
        };
        assert_eq!(plain.name, softened.name);
        assert_eq!(plain.params, softened.params);
        assert!(!softened.effects.is_empty());
        let plain_trim = trim_db(&plain);
        let softened_trim = trim_db(&softened);
        assert_ne!(
            plain_trim, softened_trim,
            "the effect chain was left out of the cache key"
        );
        assert!(
            (softened_trim - plain_trim - 6.0).abs() < 1.5,
            "a -6 dB effect moved the trim by {:.2} dB",
            softened_trim - plain_trim
        );
    }

    /// Only OpenSynth is normalised; the measurement never rewrites the patch.
    #[test]
    fn the_law_leaves_other_instruments_and_the_patch_alone() {
        let mut soundfont = preset("output.gain: 0.5");
        soundfont.plugin = None;
        soundfont.source = Some("soundfont".into());
        assert_eq!(trim_db(&soundfont), 0.0);

        let patch = preset("osc.a.level: 0.9, output.gain: 0.5");
        let before = patch.clone();
        let _ = trim_db(&patch);
        assert_eq!(patch, before, "measuring must not rewrite the preset");
    }

    /// The trim reaches the instrument through the shared parameter path.
    #[test]
    fn the_shared_parameter_path_carries_the_trim() {
        let project = oc_dsl::parse(
            "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {osc.a.level: 0.9, output.gain: 1.0}\n@track t | preset: p, instrument: synth/lead_saw\n  @phrase n [1:1 - 2:1]\n    C4 q\n",
        )
        .expect("the fixture parses");
        let params = crate::preset::builtin_track_params(
            &project,
            project.presets.first(),
            &project.tracks[0],
        );
        let trim = params
            .iter()
            .find(|(key, _)| key == TRIM_PARAM)
            .map(|(_, value)| value);
        assert_eq!(
            trim,
            Some(&ParamValue::Number(trim_db(&project.presets[0])))
        );
        assert!(
            project.presets[0]
                .params
                .iter()
                .all(|(key, _)| key != TRIM_PARAM),
            "the documented preset gained a runtime parameter"
        );
    }

    /// A preset that names the trim keeps it; the engine does not measure it.
    #[test]
    fn a_pinned_trim_is_left_alone() {
        let project = oc_dsl::parse(
            "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {osc.a.level: 0.9, output.loudness_trim_db: 0}\n@track t | preset: p, instrument: synth/lead_saw\n  @phrase n [1:1 - 2:1]\n    C4 q\n",
        )
        .expect("the fixture parses");
        let params = crate::preset::builtin_track_params(
            &project,
            project.presets.first(),
            &project.tracks[0],
        );
        let pins: Vec<_> = params
            .iter()
            .filter(|(key, _)| key == TRIM_PARAM)
            .map(|(_, value)| value)
            .collect();
        assert_eq!(pins, vec![&ParamValue::Number(0.0)]);
    }

    fn peak_dbfs(buffer: &[f32]) -> f64 {
        let peak = buffer
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(f64::from(sample.abs())));
        if peak <= 0.0 {
            f64::NEG_INFINITY
        } else {
            20.0 * peak.log10()
        }
    }

    /// Report every OpenSynth preset's own level, the trim the law gives it
    /// and the level it lands on, so a before/after table can be read off one
    /// binary.
    #[test]
    #[ignore = "reads OCP_PRESET_PROBE_PROJECT and reports each preset's level"]
    fn review_preset_levels() {
        let Some(path) = std::env::var_os("OCP_PRESET_PROBE_PROJECT") else {
            eprintln!("PRESET_LEVEL set OCP_PRESET_PROBE_PROJECT to an .ocp path");
            return;
        };
        let text = std::fs::read_to_string(&path).expect("the probe project");
        let project = oc_dsl::preset::resolve(&oc_dsl::parse(&text).expect("the probe parses"))
            .expect("the probe resolves");
        let mut raw_levels = Vec::new();
        for preset in &project.presets {
            if preset.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
                continue;
            }
            let Some(raw) = measure_preset(preset, None) else {
                eprintln!("PRESET_LEVEL name={:?} probe render failed", preset.name);
                continue;
            };
            let trim = trim_db(preset);
            let after = probe_buffer(preset, false);
            let after_rms = after.as_deref().and_then(rms_dbfs);
            let after_peak = after.as_deref().map(peak_dbfs);
            raw_levels.push(raw);
            eprintln!(
                "PRESET_LEVEL name={:?} raw_rms_db={raw:.2} trim_db={trim:+.2} after_rms_db={:.2} after_peak_db={:.2}",
                preset.name,
                after_rms.unwrap_or(f64::NAN),
                after_peak.unwrap_or(f64::NAN)
            );
        }
        raw_levels.sort_by(|left, right| left.total_cmp(right));
        if let Some(median) = raw_levels.get(raw_levels.len() / 2) {
            eprintln!(
                "PRESET_LEVEL presets={} median_raw_rms_db={median:.2}",
                raw_levels.len()
            );
        }
    }
}
