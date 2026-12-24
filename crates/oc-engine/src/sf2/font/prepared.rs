//! Control-plane SF3 preparation with the complete bank's logical addresses.
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Mutex;

use super::*;

mod input;

const MAX_LOGICAL_BYTES: usize = 512 * 1024 * 1024;

pub(in crate::sf2) struct Admission {
    pub programs: Vec<bool>,
    /// A fixed score admits all velocity layers for each recorded key.
    pub keys: Option<Vec<u128>>,
}

pub(in crate::sf2) struct PreparedFont {
    pub font: Arc<SoundFont>,
    /// None is the unchanged complete-bank fallback, not an empty admission set.
    pub admitted: Option<Admission>,
}

/// Compressed input and resolved metadata for the last bank in a graph build.
/// A renderer owns its prepared waveform and never retains this scratch.
#[derive(Default)]
pub(crate) struct StreamingBankPreparation {
    last: Option<IndexedBank>,
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    indexes: usize,
}

struct IndexedBank {
    input: input::BankSnapshot,
    plan: IndexPlan,
}

/// Prepared banks reused for the same program admission. Each entry
/// holds a whole logical waveform, so only the newest few stay resident.
const PREPARED_RESIDENT: usize = 2;

struct PreparedEntry {
    key: PathBuf,
    stamp: FileStamp,
    admitted: Vec<bool>,
    samples: Option<Vec<usize>>,
    font: Arc<SoundFont>,
}

fn prepared_banks() -> &'static Mutex<VecDeque<Arc<PreparedEntry>>> {
    static BANKS: std::sync::OnceLock<Mutex<VecDeque<Arc<PreparedEntry>>>> =
        std::sync::OnceLock::new();
    BANKS.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub(super) fn invalidate(key: &Path) {
    let mut cache = prepared_banks()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.retain(|entry| entry.key != key);
}

struct PreparedSelection {
    admission: Admission,
    samples: Option<Vec<usize>>,
}

impl PreparedSelection {
    fn new(
        font: &Arc<SoundFont>,
        select: &impl Fn(Arc<SoundFont>) -> Result<Admission, String>,
    ) -> Result<Self, String> {
        let admission = select(Arc::clone(font))?;
        check_admission(font, &admission)?;
        let samples = admission
            .keys
            .as_ref()
            .map(|_| sample_coverage(font, &admission));
        Ok(Self { admission, samples })
    }
}

enum PreparedLookup {
    Hit(PreparedFont),
    Miss(Option<PreparedSelection>),
}

/// Selection uses the same preset table for every indexed preparation of a
/// file. Check both cache slots before reading and decoding the bank again.
fn reuse_prepared(
    bank: &BankFile,
    select: &impl Fn(Arc<SoundFont>) -> Result<Admission, String>,
) -> Result<PreparedLookup, String> {
    let Some(stamp) = bank.stamp else {
        return Ok(PreparedLookup::Miss(None));
    };
    let candidates: Vec<_> = {
        let cache = prepared_banks()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if bank_cache_epoch() != bank.epoch {
            return Ok(PreparedLookup::Miss(None));
        }
        cache
            .iter()
            .rev()
            .filter(|entry| entry.key == bank.key && entry.stamp == stamp)
            .cloned()
            .collect()
    };
    let Some(newest) = candidates.first() else {
        return Ok(PreparedLookup::Miss(None));
    };
    // A same-file miss can carry the demand into the new preparation. All
    // indexed waveforms for this stamp have the same resolved layout.
    let selection = PreparedSelection::new(&newest.font, select)?;
    let Some(entry) = candidates.iter().find(|entry| {
        entry.admitted == selection.admission.programs && entry.samples == selection.samples
    }) else {
        return Ok(PreparedLookup::Miss(Some(selection)));
    };
    entry
        .font
        .check_preparation_limit(MAX_LOGICAL_BYTES)
        .map_err(|error| error.to_string())?;
    Ok(PreparedLookup::Hit(PreparedFont {
        font: Arc::clone(&entry.font),
        admitted: Some(selection.admission),
    }))
}

fn check_admission(font: &SoundFont, admitted: &Admission) -> Result<(), String> {
    if admitted.programs.len() != font.presets.len()
        || admitted
            .keys
            .as_ref()
            .is_some_and(|keys| keys.len() != font.presets.len())
    {
        return Err("SoundFont preparation returned an invalid preset admission table".into());
    }
    Ok(())
}

fn remember_prepared(
    key: PathBuf,
    stamp: FileStamp,
    admitted: &[bool],
    samples: Option<Vec<usize>>,
    font: &Arc<SoundFont>,
    epoch: u64,
) {
    let mut cache = prepared_banks()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if bank_cache_epoch() != epoch {
        return;
    }
    cache.retain(|entry| {
        !(entry.key == key
            && entry.stamp == stamp
            && entry.admitted == admitted
            && entry.samples == samples)
    });
    cache.push_back(Arc::new(PreparedEntry {
        key,
        stamp,
        admitted: admitted.to_vec(),
        samples,
        font: Arc::clone(font),
    }));
    while cache.len() > PREPARED_RESIDENT {
        cache.pop_front();
    }
}

pub(in crate::sf2) fn prepare_streaming(
    preparation: &mut StreamingBankPreparation,
    path: &Path,
    workers: crate::render_parallel::RenderWorkerOptions,
    select: impl Fn(Arc<SoundFont>) -> Result<Admission, String>,
) -> Result<PreparedFont, String> {
    let bank = BankFile::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if let Some(stamp) = &bank.stamp
        && let Some(font) = SoundFont::ready_shared_identity(&bank.key, stamp, bank.epoch)
    {
        font.check_preparation_limit(MAX_LOGICAL_BYTES)
            .map_err(|error| error.to_string())?;
        return Ok(PreparedFont {
            font,
            admitted: None,
        });
    }
    let selection = match reuse_prepared(&bank, &select)? {
        PreparedLookup::Hit(prepared) => return Ok(prepared),
        PreparedLookup::Miss(selection) => selection,
    };
    let mut unqualified = None;
    if !preparation
        .last
        .as_ref()
        .is_some_and(|indexed| indexed.input.matches(&bank))
    {
        // Drop the old compressed input before reading a different bank.
        preparation.last = None;
        let started = std::time::Instant::now();
        let input = input::BankSnapshot::read_open(bank)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        #[cfg(test)]
        {
            preparation.reads += 1;
        }
        log::debug!(
            "phase=read milliseconds={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        );
        crate::sf2::progress::report("read", 0, 0);
        let indexed_at = std::time::Instant::now();
        let mut raw = RawBank::parse(&input.bytes).map_err(|error| error.to_string())?;
        #[cfg(test)]
        {
            preparation.indexes += 1;
        }
        let samples = match index(&raw, &input.bytes, workers, MAX_LOGICAL_BYTES) {
            Ok(samples) => samples,
            Err(IndexFailure::Unindexable(reason)) => return complete_fallback(&input, reason),
            Err(error @ IndexFailure::LogicalLimit { .. }) => return Err(error.to_string()),
        };
        let original = std::mem::take(&mut raw.region.sample_headers);
        let layout = raw
            .layout(samples.frames, samples.rewritten)
            .map_err(|error| error.to_string())?;
        let indexed = IndexedBank {
            input,
            plan: IndexPlan {
                layout,
                original,
                smpl: samples.smpl,
                frames: samples.frames,
            },
        };
        if indexed.input.stamp.is_some() {
            preparation.last = Some(indexed);
        } else {
            unqualified = Some(indexed);
        }
        log::debug!(
            "phase=index milliseconds={:.3}",
            indexed_at.elapsed().as_secs_f64() * 1000.0
        );
        crate::sf2::progress::report("index", 0, 0);
    }
    let IndexedBank { input, plan } = preparation
        .last
        .as_ref()
        .or(unqualified.as_ref())
        .expect("indexed bank for this request");
    let original = &plan.original;
    let smpl = &input.bytes[plan.smpl.clone()];
    let mut font = plan.allocate()?;
    let selected_at = std::time::Instant::now();
    let PreparedSelection {
        admission: admitted,
        samples,
    } = match selection {
        Some(selection) => selection,
        None => PreparedSelection::new(&font, &select)?,
    };
    log::debug!(
        "phase=program_plan milliseconds={:.3}",
        selected_at.elapsed().as_secs_f64() * 1000.0
    );
    let selected = samples.unwrap_or_else(|| sample_coverage(&font, &admitted));
    let decoded_at = std::time::Instant::now();
    // Results retain source order independent of completion order. Each producer
    // is capped before allocation/append at its indexed span; all retained PCM
    // buffers together are bounded by the selected logical waveform's size.
    let decoded = parallel_map(selected.len(), workers, |job| {
        let index = selected[job];
        let header = &font.sample_headers[index];
        let sample = decode_sample(
            smpl,
            &original[index],
            Some((header.end - header.start) as usize),
        );
        crate::sf2::progress::report("decode", job + 1, selected.len());
        sample
    })?;
    let ready = Arc::get_mut(&mut font)
        .ok_or("SoundFont preparation retained an unexpected mutable-bank observer")?;
    let SampleBank::Points16(points) = &mut ready.sample_bank else {
        return Err("indexed SF3 preparation requires 16-bit sample points".into());
    };
    let decoded_count = selected.len();
    for (&index, sample) in selected.iter().zip(decoded) {
        let header = &ready.sample_headers[index];
        let sample = match sample {
            Ok(sample) => sample,
            // The index is a duration guess from the bank header. A stream
            // that decodes past it proves the guess wrong, so take the
            // complete parse instead of refusing the whole bank.
            Err(SampleDecodeError::Limit) => {
                return complete_fallback(
                    input,
                    format!("sample '{}' streams past its indexed span", header.name),
                );
            }
            Err(reason) => return Err(format!("sample '{}': {reason}", header.name)),
        };
        if sample.points.len() != (header.end - header.start) as usize {
            // A duration guess must never move neighboring samples or leave an
            // admitted zone backed by placeholders. Use the original full path.
            return complete_fallback(
                input,
                format!(
                    "sample '{}' decoded {} points, indexed {}",
                    header.name,
                    sample.points.len(),
                    header.end - header.start,
                ),
            );
        }
        points[header.start as usize..header.end as usize].copy_from_slice(&sample.points);
        if let Some(warning) = sample.warning {
            ready.warnings.push(warning);
        }
    }
    log::debug!(
        "phase=sample_decode milliseconds={:.3}",
        decoded_at.elapsed().as_secs_f64() * 1000.0
    );
    log::debug!(
        "[soundfont] streaming preparation decoded {decoded_count}/{} samples; logical_bytes={}",
        original.len(),
        ready.sample_bank.frames() * size_of::<i16>(),
    );
    ready.warnings.push(format!(
        "prepared {decoded_count} of {} SF3 samples for admitted streaming programs",
        original.len(),
    ));
    if let Some(stamp) = input.stamp
        && file_identity(&input.key) == Some(stamp)
    {
        let samples = admitted.keys.as_ref().map(|_| selected);
        remember_prepared(
            input.key.clone(),
            stamp,
            &admitted.programs,
            samples,
            &font,
            input.epoch,
        );
    }
    Ok(PreparedFont {
        font,
        admitted: Some(admitted),
    })
}

fn zone_has_key(zone: &Zone, keys: u128) -> bool {
    let low = zone.key_low;
    let high = zone.key_high.min(127);
    if low > high {
        return false;
    }
    keys & ((u128::MAX << low) & (u128::MAX >> (127 - high))) != 0
}

/// A degenerate loop can read points 0 and 1 outside the zone. Very large
/// tuning can overflow the voice's positive advance, then make loop wrapping
/// produce NaN and read those points too. Keep the old program footprint in
/// either case rather than changing what those out-of-zone reads can hear.
fn unproved_loop(zone: &Zone) -> bool {
    if !zone.sample_mode.loops_now(true) {
        return false;
    }
    let max_semitones = f64::from(zone.scale_tuning).abs() * 1.27
        + f64::from(zone.coarse_tune).abs()
        + f64::from(zone.fine_tune).abs() / 100.0;
    zone.loop_end <= zone.loop_start || max_semitones > 6000.0
}

fn sample_coverage(font: &SoundFont, admitted: &Admission) -> Vec<usize> {
    let mut keys = admitted.keys.as_deref();
    let mut ranges = Vec::new();
    'coverage: loop {
        for (index, preset) in font.presets.iter().enumerate() {
            let preset_keys = keys.map(|keys| keys[index]);
            if !admitted.programs[index] || preset_keys == Some(0) {
                continue;
            }
            for zone in preset.zones() {
                if let Some(keys_for_preset) = preset_keys {
                    if !zone_has_key(zone, keys_for_preset) {
                        continue;
                    }
                    if unproved_loop(zone) {
                        keys = None;
                        ranges.clear();
                        continue 'coverage;
                    }
                }
                // Linear interpolation can read one point beyond the final
                // played point, including across sample boundaries.
                ranges.push((
                    zone.start,
                    zone.end
                        .saturating_add(1)
                        .min(font.sample_bank.frames() as u64),
                ));
            }
        }
        break;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    let mut selected = Vec::new();
    let mut range_index = 0;
    for (index, header) in font.sample_headers.iter().enumerate() {
        while range_index < merged.len() && merged[range_index].1 <= u64::from(header.start) {
            range_index += 1;
        }
        if range_index == merged.len() {
            break;
        }
        if merged[range_index].0 < u64::from(header.end) {
            selected.push(index);
        }
    }
    selected
}

fn complete_fallback(
    input: &input::BankSnapshot,
    reason: impl std::fmt::Display,
) -> Result<PreparedFont, String> {
    log::debug!("[soundfont] using complete bank preparation: {reason}");
    Ok(PreparedFont {
        font: input.full_font(MAX_LOGICAL_BYTES)?,
        admitted: None,
    })
}

#[derive(Debug, thiserror::Error)]
enum IndexFailure {
    #[error("{0}")]
    Unindexable(String),
    #[error("SF3 logical waveform exceeds the {limit}-byte streaming preparation limit")]
    LogicalLimit { limit: usize },
}
impl From<String> for IndexFailure {
    fn from(reason: String) -> Self {
        Self::Unindexable(reason)
    }
}
impl From<&str> for IndexFailure {
    fn from(reason: &str) -> Self {
        Self::Unindexable(reason.into())
    }
}

fn index(
    raw: &RawBank<'_>,
    bytes: &[u8],
    workers: crate::render_parallel::RenderWorkerOptions,
    limit: usize,
) -> Result<IndexedSamples, IndexFailure> {
    let mut smpl = None;
    for chunk in ChunkReader::list(raw.sdta.data, b"sdta").map_err(|error| error.to_string())? {
        let chunk = chunk.map_err(|error| error.to_string())?;
        if &chunk.id == b"smpl" {
            smpl = Some(chunk.data);
        }
    }
    let smpl = smpl.ok_or("bank has no sample data")?;
    let original = &raw.region.sample_headers;
    if !original.iter().any(|header| {
        smpl.get(header.start as usize..)
            .is_some_and(vorbis::is_ogg)
    }) {
        return Err("uncompressed banks use the complete shared loader".into());
    }
    let counts = parallel_map(original.len(), workers, |index| {
        let header = &original[index];
        let region = smpl
            .get(header.start as usize..header.end as usize)
            .ok_or_else(|| {
                format!(
                    "sample '{}' has invalid compressed byte bounds",
                    header.name
                )
            })?;
        if vorbis::is_ogg(region) {
            vorbis::indexed_frames(region)
                .map_err(|reason| format!("sample '{}': {reason}", header.name))
        } else {
            Ok(region.len() / 2)
        }
    })?;
    let mut rewritten = Vec::with_capacity(original.len());
    let mut frames = 0_usize;
    for (header, count) in original.iter().zip(counts) {
        let count = count?;
        let start = frames;
        frames = frames
            .checked_add(count)
            .ok_or(IndexFailure::LogicalLimit { limit })?;
        if frames > u32::MAX as usize || frames > limit / size_of::<i16>() {
            return Err(IndexFailure::LogicalLimit { limit });
        }
        rewritten.push(SampleHeader {
            start: start as u32,
            end: frames as u32,
            loop_start: start.saturating_add(header.loop_start as usize).min(frames) as u32,
            loop_end: start.saturating_add(header.loop_end as usize).min(frames) as u32,
            ..header.clone()
        });
    }
    if frames == 0 {
        return Err("SF3 logical waveform has no points".into());
    }
    // Keep a checked byte range into the snapshot so the indexed layout
    // can be retained without borrowing its own input.
    let start = (smpl.as_ptr() as usize)
        .checked_sub(bytes.as_ptr() as usize)
        .ok_or("sample payload is outside the bank")?;
    let end = start
        .checked_add(smpl.len())
        .filter(|&end| end <= bytes.len())
        .ok_or("sample payload is outside the bank")?;
    Ok(IndexedSamples {
        rewritten,
        smpl: start..end,
        frames,
    })
}

struct IndexedSamples {
    rewritten: Vec<SampleHeader>,
    smpl: Range<usize>,
    frames: usize,
}

struct IndexPlan {
    layout: BankLayout,
    original: Vec<SampleHeader>,
    smpl: Range<usize>,
    frames: usize,
}

impl IndexPlan {
    fn allocate(&self) -> Result<Arc<SoundFont>, String> {
        let frames = self.frames;
        let layout = std::alloc::Layout::array::<i16>(frames).map_err(|error| error.to_string())?;
        // SAFETY: layout is a nonzero, bounded i16 array allocation. Zero is a valid
        // i16 representation. Ownership transfers immediately to Vec with identical
        // size/alignment/capacity; no Rust loop touches pages for unrelated samples.
        let points = unsafe {
            let pointer = std::alloc::alloc_zeroed(layout).cast::<i16>();
            if pointer.is_null() {
                return Err("cannot allocate the SF3 logical streaming waveform".into());
            }
            Vec::from_raw_parts(pointer, frames, frames)
        };
        Ok(Arc::new(
            self.layout
                .clone()
                .with_samples(SampleBank::Points16(points), true),
        ))
    }
}

/// Control-plane preparation only. Worker count comes from the owning request,
/// bounded by the SF3 preparation cap. No worker outlives this operation.
fn parallel_map<T: Send>(
    count: usize,
    options: crate::render_parallel::RenderWorkerOptions,
    operation: impl Fn(usize) -> T + Sync,
) -> Result<Vec<T>, String> {
    let workers = options
        .workers()
        .min(crate::sf2::MAX_SF3_PREPARATION_WORKERS)
        .min(count);
    if workers < 2 {
        return Ok((0..count).map(operation).collect());
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        let mut failure = None;
        for _ in 0..workers {
            let next = &next;
            let operation = &operation;
            match std::thread::Builder::new()
                .name("sf3-prepare".into())
                .spawn_scoped(scope, move || {
                    let mut results = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if index >= count {
                            break;
                        }
                        results.push((index, operation(index)));
                    }
                    results
                }) {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    failure = Some(format!("cannot start SF3 preparation worker: {error}"));
                    break;
                }
            }
        }
        let mut ordered = Vec::with_capacity(count);
        // Join every admitted worker even after a spawn/join failure. No
        // detached scoped handle can rethrow during scope's implicit cleanup.
        for handle in handles {
            match handle.join() {
                Ok(results) => ordered.extend(results),
                Err(_) => {
                    failure.get_or_insert_with(|| "SF3 preparation worker panicked".into());
                }
            }
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        ordered.sort_unstable_by_key(|(index, _)| *index);
        Ok(ordered.into_iter().map(|(_, value)| value).collect())
    })
}
