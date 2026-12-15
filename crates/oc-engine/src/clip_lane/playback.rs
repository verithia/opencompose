//! The render producer requests a bounded window before dispatch. A track job
//! sees only a resident source or an immutable, already placed stereo window.

use super::*;
use std::ops::Range;

const MAX_FRAMES: usize = 16_384;
const WINDOW_BYTES: usize = 16 * 1024 * 1024;
const FRAME_BYTES: usize = 2 * size_of::<f32>();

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
    fn get(&self, range: &Range<u64>) -> Option<&[f32]> {
        let index = |time: u64| {
            usize::try_from(time.checked_sub(self.start)?)
                .ok()?
                .checked_mul(2)
        };
        self.samples.get(index(range.start)?..index(range.end)?)
    }
}

struct Request {
    index: usize,
    source: Arc<ClipLane>,
    start: u64,
    frames: usize,
}

type Reply = Vec<(usize, Result<Window, String>)>;

struct Reader {
    send: mpsc::SyncSender<Vec<Request>>,
    receive: mpsc::Receiver<Reply>,
    pending: Option<Range<u64>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Reader {
    fn spawn() -> Result<Self, String> {
        let (send, requests) = mpsc::sync_channel::<Vec<Request>>(1);
        let (replies, receive) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        std::thread::Builder::new()
            .name("clip-window".into())
            .spawn(move || {
                while let Ok(batch) = requests.recv() {
                    let mut results = Vec::with_capacity(batch.len());
                    for request in batch {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        let mut samples = vec![0.; request.frames * 2];
                        // Reuse the exact timeline, loop, delay, gain and envelope
                        // equations, including their order of operations.
                        let start = request.start;
                        let result = request
                            .source
                            .mix_into(start, &mut samples)
                            .map(|()| Window { start, samples });
                        results.push((request.index, result));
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
            cancelled,
        })
    }
}

#[derive(Default)]
pub(super) struct PlaybackWindows {
    spooled: Vec<usize>,
    reader: Option<Reader>,
}

impl PlaybackWindows {
    pub(super) fn register(&mut self, index: usize, lane: &ClipLane) {
        if !lane.audio.samples.is_resident() {
            self.spooled.push(index);
        }
    }

    pub(super) fn ready(
        &mut self,
        lanes: &mut [PlaybackLane],
        block: Range<u64>,
    ) -> Result<bool, String> {
        if self.spooled.is_empty() || block.is_empty() {
            return Ok(true);
        }
        let disconnected = || "Playback window reader stopped".to_string();
        if let Some(reader) = &mut self.reader
            && reader.pending.is_some()
        {
            match reader.receive.try_recv() {
                Ok(results) => {
                    let requested = reader.pending.take();
                    // A failed old seek is irrelevant at a different playback position.
                    // Successful windows still need the absolute coverage check below.
                    for (index, result) in results {
                        let slot = &mut lanes[index];
                        let range = slot.overlap(&block);
                        if !range.is_empty()
                            && (result.is_ok() || requested.as_ref() == Some(&block))
                        {
                            slot.window = Some(result?);
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        // Loaded slots are immutable for this graph. A seek can reuse a
        // completed read only if its absolute interval covers the new demand.
        let mut missing = 0;
        let mut available = WINDOW_BYTES / FRAME_BYTES;
        for &index in &self.spooled {
            let slot = &mut lanes[index];
            let range = slot.overlap(&block);
            if !range.is_empty()
                && let Some(window) = &slot.window
                && window.get(&range).is_some()
            {
                available -= window.samples.len() / 2;
            } else {
                slot.window = None;
                missing += usize::from(!range.is_empty());
            }
        }
        if missing == 0 {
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
        if available / missing < frames {
            // Retained lookahead must not prevent admission of the current
            // block. Give every overlapping placement the same smaller share.
            missing = 0;
            for &index in &self.spooled {
                let slot = &mut lanes[index];
                slot.window = None;
                missing += usize::from(!slot.overlap(&block).is_empty());
            }
            available = WINDOW_BYTES / FRAME_BYTES;
        }
        let span = (available / missing).min(MAX_FRAMES);
        if span < frames {
            return Err("Overlapping audio exceeds the playback window budget".into());
        }
        let mut batch = Vec::with_capacity(missing);
        for &index in &self.spooled {
            let slot = &lanes[index];
            if slot.window.is_some() || slot.overlap(&block).is_empty() {
                continue;
            }
            let range = slot.overlap(&(block.start..block.start.saturating_add(span as u64)));
            batch.push(Request {
                index,
                source: slot.lane.clone(),
                start: range.start,
                frames: (range.end - range.start) as usize,
            });
        }
        if self.reader.is_none() {
            self.reader = Some(Reader::spawn()?);
        }
        let reader = self.reader.as_mut().expect("reader initialized");
        reader.send.try_send(batch).map_err(|_| disconnected())?;
        reader.pending = Some(block);
        Ok(false)
    }
}

impl ClipLanes {
    pub(super) fn with_lanes(lanes: Vec<ClipLane>, loading: Option<PendingClips>) -> Self {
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
        }
    }

    /// The graph holds this immutable view only for the admitted block.
    pub fn playback_lane(&self, index: usize) -> Option<&PlaybackLane> {
        self.lanes.get(index)
    }

    /// Mix a block after the same readiness check as the parallel path.
    pub fn mix_prepared(&self, start: u64, tracks: &mut [Vec<f32>]) -> Result<(), String> {
        for slot in &self.lanes {
            if let Some(output) = tracks.get_mut(slot.lane.track) {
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
        };
        (ClipLanes::with_lanes(vec![lane], None), file)
    }

    fn wait(lanes: &mut ClipLanes, start: u64) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !lanes.ready_for(start, start + 4096)? {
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
    fn seek_during_a_read_replaces_the_demand_without_reusing_the_wrong_block() {
        let (mut lanes, _) = spooled();
        assert!(!lanes.ready_for(0, 4096).unwrap());
        wait(&mut lanes, 31999).unwrap();
        let mut direct = [vec![0.; 8192]];
        let mut prepared = direct.clone();
        lanes.mix_into(31999, &mut direct).unwrap();
        lanes.mix_prepared(31999, &mut prepared).unwrap();
        assert_eq!(direct, prepared);
        assert!(lanes.ready_for(0, MAX_FRAMES as u64 + 1).is_err());
    }
}
