//! The render producer requests a bounded window before dispatch. A track job
//! sees only a resident source or an immutable, already placed stereo window.

use super::*;
use std::ops::Range;

const MAX_FRAMES: usize = 16_384;
const WINDOW_BYTES: usize = 16 * 1024 * 1024;
const FRAME_BYTES: usize = 2 * size_of::<f32>();
const READ_FRAMES: usize = 2_048;

pub struct PlaybackLane {
    pub(super) lane: Arc<ClipLane>,
    window: Option<Window>,
}

impl From<ClipLane> for PlaybackLane {
    fn from(lane: ClipLane) -> Self {
        Self {
            lane: Arc::new(lane),
            window: None,
        }
    }
}

impl PlaybackLane {
    fn overlap(&self, block: &Range<u64>) -> Range<u64> {
        let start = self.lane.start_frame();
        start.max(block.start)
            ..start
                .saturating_add(self.lane.length_frames() as u64)
                .min(block.end)
    }

    /// A graph job must never fall through to the file reader on a miss.
    pub fn mix_into(&self, start: u64, output: &mut [f32]) -> Result<(), String> {
        if self.lane.audio.samples.is_resident() {
            return self.lane.mix_into(start, output);
        }
        let range = self.overlap(&(start..start.saturating_add((output.len() / 2) as u64)));
        if range.is_empty() {
            return Ok(());
        }
        let samples = self
            .window
            .as_ref()
            .and_then(|window| window.get(&range))
            .ok_or_else(|| {
                format!(
                    "Audio clip '{}': playback window is not prepared",
                    self.lane.audio.name
                )
            })?;
        let offset = (range.start - start) as usize * 2;
        for (out, sample) in output[offset..].iter_mut().zip(samples) {
            *out += *sample;
        }
        Ok(())
    }
}

struct Window {
    start: u64,
    samples: Vec<f32>,
}

impl Window {
    fn reaches(&self, frame: u64) -> bool {
        frame
            .checked_sub(self.start)
            .is_some_and(|offset| offset <= (self.samples.len() / 2) as u64)
    }

    fn get(&self, range: &Range<u64>) -> Option<&[f32]> {
        let index = |time: u64| {
            usize::try_from(time.checked_sub(self.start)?)
                .ok()?
                .checked_mul(2)
        };
        self.samples.get(index(range.start)?..index(range.end)?)
    }
}

struct ReadWindow {
    index: usize,
    source: Arc<ClipLane>,
    start: u64,
    frames: usize,
    required: usize,
}

struct Batch {
    windows: Vec<ReadWindow>,
    superseded: Arc<AtomicBool>,
}

struct Demand {
    block: Range<u64>,
    superseded: Arc<AtomicBool>,
}

type Reply = Vec<(usize, Result<Window, String>)>;

struct Reader {
    send: mpsc::SyncSender<Batch>,
    receive: mpsc::Receiver<Reply>,
    pending: Option<Demand>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(demand) = &self.pending {
            demand.superseded.store(true, Ordering::Release);
        }
    }
}

impl Reader {
    fn spawn() -> Result<Self, String> {
        Self::spawn_with(|window, start, samples| window.source.mix_into(start, samples))
    }

    fn spawn_with(
        mut mix: impl FnMut(&ReadWindow, u64, &mut [f32]) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        let (send, requests) = mpsc::sync_channel::<Batch>(1);
        let (replies, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("clip-window".into())
            .spawn(move || {
                while let Ok(batch) = requests.recv() {
                    let mut results = Vec::with_capacity(batch.windows.len());
                    let superseded = || batch.superseded.load(Ordering::Acquire);
                    for window in &batch.windows {
                        if superseded() {
                            break;
                        }
                        let mut samples = vec![0.; window.frames * 2];
                        let result = (|| {
                            let (required, extra) = samples.split_at_mut(window.required * 2);
                            let next = window.start + window.required as u64;
                            for (needed, start, samples) in
                                [(true, window.start, required), (false, next, extra)]
                            {
                                for (index, chunk) in
                                    samples.chunks_mut(READ_FRAMES * 2).enumerate()
                                {
                                    if superseded() {
                                        return Ok(None);
                                    }
                                    let start = start + (index * READ_FRAMES) as u64;
                                    if let Err(error) = mix(window, start, chunk) {
                                        // A later block can request the unread
                                        // extent and receive its read error.
                                        return if needed {
                                            Err(error)
                                        } else {
                                            Ok(Some(window.required))
                                        };
                                    }
                                }
                            }
                            Ok(Some(window.frames))
                        })();
                        match result {
                            Ok(None) => break,
                            Ok(Some(frames)) => {
                                samples.truncate(frames * 2);
                                results.push((
                                    window.index,
                                    Ok(Window {
                                        start: window.start,
                                        samples,
                                    }),
                                ));
                            }
                            Err(error) => results.push((window.index, Err(error))),
                        }
                    }
                    // Release stale PCM before acknowledging it. The producer
                    // admits another batch only once this memory is free.
                    if superseded() {
                        results.clear();
                    }
                    if replies.send(results).is_err() {
                        return;
                    }
                }
            })
            .map_err(|err| format!("Cannot prepare playback windows: {err}"))?;
        Ok(Self {
            send,
            receive,
            pending: None,
        })
    }
}

#[derive(Default)]
pub(super) struct PlaybackWindows {
    spooled: Vec<usize>,
    reader: Option<Reader>,
    prepared_through: Option<u64>,
}

impl PlaybackWindows {
    pub(super) fn register(&mut self, index: usize, lane: &ClipLane) {
        if !lane.audio.samples.is_resident() {
            self.spooled.push(index);
        }
    }

    pub(super) fn supersede(&mut self) {
        self.prepared_through = None;
        if let Some(demand) = self
            .reader
            .as_ref()
            .and_then(|reader| reader.pending.as_ref())
        {
            demand.superseded.store(true, Ordering::Release);
        }
    }

    pub(super) fn ready(
        &mut self,
        lanes: &mut [PlaybackLane],
        block: Range<u64>,
        track_mask: Option<&[bool]>,
    ) -> Result<bool, String> {
        if self.spooled.is_empty() {
            return Ok(true);
        }
        let disconnected = || "Playback window reader stopped".to_string();
        if let Some(reader) = &mut self.reader
            && let Some(demand) = &reader.pending
        {
            let current = demand.block == block && !demand.superseded.load(Ordering::Acquire);
            if !current {
                demand.superseded.store(true, Ordering::Release);
            }
            match reader.receive.try_recv() {
                Ok(results) => {
                    reader.pending = None;
                    for (index, result) in results {
                        let slot = &mut lanes[index];
                        if !track_is_included(track_mask, slot.lane.track) {
                            continue;
                        }
                        let range = slot.overlap(&block);
                        match result {
                            Ok(window) if !range.is_empty() && window.get(&range).is_some() => {
                                slot.window = Some(window);
                            }
                            Err(error) if current => return Err(error),
                            _ => {}
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
                Err(mpsc::TryRecvError::Empty) if current => return Ok(false),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if block.is_empty() {
            return Ok(true);
        }

        // Loaded slots are immutable for this graph. A seek can reuse a
        // completed read only if its absolute interval covers the new demand.
        let mut available = WINDOW_BYTES / FRAME_BYTES;
        let mut missing = Vec::new();
        let mut required = 0usize;
        let mut sequential = self.prepared_through == Some(block.start);
        for &index in &self.spooled {
            let slot = &mut lanes[index];
            if !track_is_included(track_mask, slot.lane.track) {
                slot.window = None;
                continue;
            }
            let range = slot.overlap(&block);
            if !range.is_empty()
                && let Some(window) = &slot.window
                && window.get(&range).is_some()
            {
                available -= window.samples.capacity() / 2;
            } else {
                if !range.is_empty() {
                    sequential &= slot
                        .window
                        .as_ref()
                        .is_some_and(|window| window.reaches(range.start));
                    missing.push(index);
                    required = required.saturating_add((range.end - range.start) as usize);
                }
                slot.window = None;
            }
        }
        if missing.is_empty() {
            self.prepared_through = Some(block.end);
            return Ok(true);
        }
        if self.reader.as_ref().is_some_and(|r| r.pending.is_some()) {
            return Ok(false);
        }
        let frames = usize::try_from(block.end - block.start)
            .map_err(|_| "Playback window exceeds address space")?;
        if frames > MAX_FRAMES {
            return Err("Playback block exceeds the window limit".into());
        }
        if required > available {
            // Reclaim retained lookahead only when the actual missing overlaps
            // cannot fit. Admission charges each placement for the part read.
            missing.clear();
            required = 0;
            for &index in &self.spooled {
                let slot = &mut lanes[index];
                slot.window = None;
                if !track_is_included(track_mask, slot.lane.track) {
                    continue;
                }
                let range = slot.overlap(&block);
                if !range.is_empty() {
                    missing.push(index);
                    required = required.saturating_add((range.end - range.start) as usize);
                }
            }
            available = WINDOW_BYTES / FRAME_BYTES;
        }
        if required > available {
            return Err("Overlapping audio exceeds the playback window budget".into());
        }
        let demand_range = |span| block.start..block.start.saturating_add(span as u64);
        let footprint = |span| {
            let demand = demand_range(span);
            missing.iter().fold(0usize, |total, &index| {
                let range = lanes[index].overlap(&demand);
                total.saturating_add((range.end - range.start) as usize)
            })
        };
        let span = if !sequential {
            frames
        } else if footprint(MAX_FRAMES) <= available {
            MAX_FRAMES
        } else {
            let mut low = frames;
            let mut high = MAX_FRAMES;
            while high - low > 1 {
                let mid = low + (high - low) / 2;
                if footprint(mid) <= available {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            low
        };
        let demand = demand_range(span);
        let windows = missing
            .into_iter()
            .map(|index| {
                let slot = &lanes[index];
                let range = slot.overlap(&demand);
                let overlap = slot.overlap(&block);
                ReadWindow {
                    index,
                    source: slot.lane.clone(),
                    start: range.start,
                    frames: (range.end - range.start) as usize,
                    required: (overlap.end - overlap.start) as usize,
                }
            })
            .collect();
        if self.reader.is_none() {
            self.reader = Some(Reader::spawn()?);
        }
        let reader = self.reader.as_mut().expect("reader initialized");
        let superseded = Arc::new(AtomicBool::new(false));
        reader
            .send
            .try_send(Batch {
                windows,
                superseded: superseded.clone(),
            })
            .map_err(|_| disconnected())?;
        reader.pending = Some(Demand { block, superseded });
        Ok(false)
    }
}

impl ClipLanes {
    pub(super) fn with_lanes(
        lanes: Vec<ClipLane>,
        loading: Option<PendingClips>,
        track_mask: Option<Arc<[bool]>>,
    ) -> Self {
        let mut windows = PlaybackWindows::default();
        let lanes = lanes
            .into_iter()
            .enumerate()
            .map(|(index, lane)| {
                windows.register(index, &lane);
                lane.into()
            })
            .collect();
        Self {
            lanes,
            windows,
            loading,
            track_mask,
        }
    }

    /// The graph holds this immutable view only for the admitted block.
    pub fn playback_lane(&self, index: usize) -> Option<&PlaybackLane> {
        self.lanes.get(index)
    }

    /// Mix a block after the same readiness check as the parallel path.
    pub fn mix_prepared(&self, start: u64, tracks: &mut [Vec<f32>]) -> Result<(), String> {
        for slot in &self.lanes {
            if self.track_included(slot.lane.track)
                && let Some(output) = tracks.get_mut(slot.lane.track)
            {
                slot.mix_into(start, output)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_pcm::ScratchDisk;
    use std::io::Write;

    fn spooled() -> (ClipLanes, std::fs::File) {
        let mut file = tempfile::tempfile().unwrap();
        let samples: Vec<_> = (0..8000)
            .map(|i| [i as f32 / 8000., -(i as f32) / 8000.])
            .collect();
        let data = bytemuck::cast_slice(&samples);
        file.write_all(data).unwrap();
        let lease = ScratchDisk::new(data.len() as u64)
            .reserve(data.len() as u64)
            .unwrap();
        let pcm = ClipPcm::temporary_file(file.try_clone().unwrap(), samples.len(), 0, lease);
        let lane = ClipLane {
            track: 0,
            audio: PlacementMix {
                name: "tape".into(),
                start: 0,
                frames: 64_000,
                placement: PcmPlacement {
                    offset: 12,
                    loop_frames: 3200,
                    frames: 64_000,
                    reverse: true,
                },
                stereo_offset: [0, 17],
                gain: 0.75,
                fades: Default::default(),
                points: Default::default(),
                clock: crate::audio_clip::SourceClock::bypass(8000),
                samples: pcm,
                muted: false,
            },
            playback_pin: None,
            media: None,
            vocal_reference: None,
        };
        (ClipLanes::with_lanes(vec![lane], None, None), file)
    }

    fn wait(lanes: &mut ClipLanes, start: u64) -> Result<(), String> {
        wait_for(lanes, start..start + 4096)
    }

    fn wait_for(lanes: &mut ClipLanes, block: Range<u64>) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !lanes.ready_for(block.start, block.end)? {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        Ok(())
    }

    #[test]
    fn graph_reads_the_prepared_stereo_placement_without_reopening_the_spool() {
        let (mut lanes, file) = spooled();
        let mut reference = [vec![0.2; 8192]];
        let mut actual = reference.clone();
        lanes.mix_into(3011, &mut reference).unwrap();
        assert!(lanes.mix_prepared(3011, &mut actual).is_err());
        assert!(!lanes.ready_for(3011, 7107).unwrap());
        wait(&mut lanes, 3011).unwrap();
        file.set_len(0).unwrap();
        assert!(lanes.ready_for(3011, 7107).unwrap());
        lanes.mix_prepared(3011, &mut actual).unwrap();
        assert_eq!(reference, actual);
        assert!(lanes.mix_prepared(40000, &mut actual).is_err());
        assert!(wait(&mut lanes, 40000).is_err());
    }

    #[test]
    fn a_preview_mask_supersedes_an_in_flight_spool_read_and_keeps_the_media() {
        let (mut lanes, _) = spooled();
        let (call, calls) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        lanes.windows.reader = Some(
            Reader::spawn_with(move |window, start, samples| {
                call.send(start).unwrap();
                if start == 0 {
                    paused.recv().unwrap();
                    return Err("Masked read failed".into());
                }
                window.source.mix_into(start, samples)
            })
            .unwrap(),
        );
        assert!(!lanes.ready_for(0, 4096).unwrap());
        assert_eq!(calls.recv_timeout(Duration::from_secs(3)).unwrap(), 0);

        lanes.set_track_mask(Some(Arc::from([false])), 0);
        assert!(lanes.ready_for(0, 4096).unwrap());
        let mut silent = [vec![0.0; 8192]];
        lanes.mix_prepared(0, &mut silent).unwrap();
        assert!(silent[0].iter().all(|&sample| sample == 0.0));
        resume.send(()).unwrap();

        lanes.set_track_mask(None, 8192);
        wait(&mut lanes, 8192).unwrap();
        assert_eq!(calls.recv_timeout(Duration::from_secs(3)).unwrap(), 8192);
        let mut direct = [vec![0.0; 8192]];
        let mut prepared = direct.clone();
        lanes.mix_into(8192, &mut direct).unwrap();
        lanes.mix_prepared(8192, &mut prepared).unwrap();
        assert_eq!(prepared, direct);
        assert!(prepared[0].iter().any(|&sample| sample != 0.0));
    }

    #[test]
    fn seek_during_a_read_replaces_the_demand_without_reusing_the_wrong_block() {
        let (mut lanes, _) = spooled();
        let (call, calls) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        lanes.windows.reader = Some(
            Reader::spawn_with(move |window, start, samples| {
                call.send((window.index, start, samples.len() / 2)).unwrap();
                if start == 0 {
                    paused.recv().unwrap();
                }
                window.source.mix_into(start, samples)
            })
            .unwrap(),
        );
        assert!(!lanes.ready_for(0, 4096).unwrap());
        assert_eq!(
            calls.recv_timeout(Duration::from_secs(3)).unwrap(),
            (0, 0, READ_FRAMES)
        );
        assert!(!lanes.ready_for(16000, 20096).unwrap());
        assert!(!lanes.ready_for(31999, 36095).unwrap());
        resume.send(()).unwrap();
        wait(&mut lanes, 31999).unwrap();
        assert_eq!(
            calls.recv_timeout(Duration::from_secs(3)).unwrap(),
            (0, 31999, READ_FRAMES)
        );
        let mut direct = [vec![0.; 8192]];
        let mut prepared = direct.clone();
        lanes.mix_into(31999, &mut direct).unwrap();
        lanes.mix_prepared(31999, &mut prepared).unwrap();
        assert_eq!(direct, prepared);
        assert!(lanes.ready_for(0, MAX_FRAMES as u64 + 1).is_err());
    }

    #[test]
    fn fresh_and_discontinuous_demands_read_only_the_current_block() {
        let (mut lanes, _) = spooled();
        let (call, calls) = mpsc::channel();
        lanes.windows.reader = Some(
            Reader::spawn_with(move |window, start, samples| {
                call.send((start, samples.len() / 2)).unwrap();
                window.source.mix_into(start, samples)
            })
            .unwrap(),
        );
        wait_for(&mut lanes, 0..1024).unwrap();
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [(0, 1024)]);
        wait(&mut lanes, 1024).unwrap();
        let sequential: usize = calls.try_iter().map(|(_, frames)| frames).sum();
        assert_eq!(sequential, MAX_FRAMES);
        wait_for(&mut lanes, 32_000..33_024).unwrap();
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [(32_000, 1024)]);
    }

    #[test]
    fn lookahead_failure_leaves_the_demanded_pcm_playable() {
        let (mut lanes, _) = spooled();
        lanes.windows.reader = Some(
            Reader::spawn_with(|window, start, samples| {
                if start >= 8192 {
                    return Err("Cannot read this spool extent".into());
                }
                window.source.mix_into(start, samples)
            })
            .unwrap(),
        );
        wait(&mut lanes, 0).unwrap();
        wait(&mut lanes, 4096).unwrap();
        let mut reference = [vec![0.; 8192]];
        let mut prepared = reference.clone();
        lanes.mix_into(4096, &mut reference).unwrap();
        lanes.mix_prepared(4096, &mut prepared).unwrap();
        assert_eq!(reference, prepared);
        assert_eq!(
            wait(&mut lanes, 8192).unwrap_err(),
            "Cannot read this spool extent"
        );
    }

    #[test]
    fn playback_budget_charges_actual_overlap_and_rejects_a_full_overflow() {
        let (mut lanes, _) = spooled();
        let count = WINDOW_BYTES / FRAME_BYTES / MAX_FRAMES + 1;
        let original = lanes.lanes.pop().unwrap().lane;
        for _ in 0..count {
            lanes.lanes.push(PlaybackLane {
                lane: original.clone(),
                window: None,
            });
        }
        lanes.windows.spooled = (0..count).collect();
        let end = MAX_FRAMES as u64;
        assert!(lanes.ready_for(0, end).is_err());
        assert!(lanes.windows.reader.is_none());

        let mut original = original;
        lanes.lanes.clear();
        let lane = Arc::get_mut(&mut original).unwrap();
        lane.audio.start = end - 1;
        lane.audio.frames = 1;
        for _ in 0..count {
            lanes.lanes.push(PlaybackLane {
                lane: original.clone(),
                window: None,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !lanes.ready_for(0, end).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        for slot in &lanes.lanes {
            assert_eq!(slot.window.as_ref().unwrap().samples.len(), 2);
        }
        let mut direct = [vec![0.; MAX_FRAMES * 2]];
        let mut prepared = direct.clone();
        lanes.mix_into(0, &mut direct).unwrap();
        lanes.mix_prepared(0, &mut prepared).unwrap();
        assert_eq!(direct, prepared);
        assert_ne!(prepared[0][MAX_FRAMES * 2 - 2], 0.0);
    }
}
