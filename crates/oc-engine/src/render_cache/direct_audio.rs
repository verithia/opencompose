//! Static audio-only seeks. Track order determines both sum order and
//! diagnostic precedence. Only independent source preparation runs in parallel.
//!
//! This is an offline-only, history-free pass outside the block DAG: its
//! bounded tape/musical windows, width witnesses and media validation are not
//! live block-source nodes. The live DAG deliberately does not carry these
//! whole-window proofs.
mod linked;

use super::*;
use crate::render_cancel::{self, CancelToken};

pub(super) struct Pass<'a> {
    pub prior: &'a [Option<Evidence>],
    pub fingerprints: &'a [u64],
    pub project: &'a Project,
    pub clips: &'a HashMap<&'a str, Vec<&'a oc_dsl::ast::AudioClip>>,
    pub start: u64,
    pub frames: usize,
    pub skip: usize,
    pub sample_rate: u32,
    pub root: Option<&'a Path>,
    pub cancel: Option<&'a CancelToken>,
}

/// Only static, insert-free tracks take this path. The source fingerprint
/// includes ordered placements, transforms, quality, clock and media versions.
#[derive(Clone, Copy)]
pub(super) struct Evidence {
    fingerprint: u64,
    rate: u32,
    balance: bool,
    width: SourceWidth,
}

pub(super) struct Output {
    pub evidence: Option<Evidence>,
    #[cfg(test)]
    pub probe_frames: usize,
    pub samples: Vec<f32>,
    pub width: SourceWidth,
}

// One width probe at a time per worker, at most 8 MiB even on a long
// seek. A large output still uses the ordinary range budget.
const WIDTH_BLOCK: usize = 1 << 20;

fn capacity(workers: usize, tracks: usize) -> usize {
    workers.min(tracks).clamp(1, 8)
}

pub(super) fn admit_width_probes(
    memory: &mut crate::render_memory::PcmBudget,
    workers: usize,
    tracks: usize,
) -> Result<(), String> {
    memory.stereo(WIDTH_BLOCK, capacity(workers, tracks))
}

impl Pass<'_> {
    fn track(
        &self,
        index: usize,
        prefix: &mut Vec<f32>,
        shared: &linked::Shared,
    ) -> Result<Output, String> {
        let name = self.project.tracks[index].name.as_str();
        let clips = self.clips.get(name).ok_or("Missing clip track")?;
        let start = self.start.saturating_add(self.skip as u64);
        let mut samples = vec![0.0; (self.frames - self.skip) * 2];
        let cancellation = self
            .cancel
            .map(|c| crate::clip_pcm::ClipCancellation::new(c.atomic(), &|| false));
        let reader = linked::Reader::new(
            self.project,
            self.sample_rate,
            self.root,
            cancellation.unwrap_or_default(),
            shared,
        );
        let mut bounds = Vec::with_capacity(clips.len());
        let mut last = start;
        for clip in clips {
            if clip.muted {
                continue;
            }
            if render_cancel::stopped(self.cancel) {
                return Err(render_cancel::cancelled());
            }
            let (from, frames) =
                crate::audio_clip::range_frames(self.project, clip, self.sample_rate)
                    .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
            let end = from.saturating_add(frames);
            last = last.max(end);
            bounds.push((from, end, *clip));
            if end <= start {
                crate::audio_clip::validate_earlier_media(
                    self.project,
                    clip,
                    self.sample_rate,
                    self.root,
                    cancellation.unwrap_or_default(),
                )?;
                continue;
            }
            reader.mix(&mut samples, start, clip)?;
        }
        // A stereo sum already proves the track is stereo. For a silent
        // sum either pan law gives silence. Only audible dual-mono material
        // can depend on a witness elsewhere in the track.
        if render_cancel::stopped(self.cancel) {
            return Err(render_cancel::cancelled());
        }
        #[cfg(test)]
        let mut probe_frames = 0usize;
        let balance = self.project.tracks[index].mix.stereo_balance;
        let fingerprint = self.fingerprints.get(index).copied();
        let known = self.prior.get(index).copied().flatten().filter(|proof| {
            Some(proof.fingerprint) == fingerprint
                && proof.rate == self.sample_rate
                && proof.balance == balance
        });
        let mut width = if balance || known.is_some_and(|proof| proof.width == SourceWidth::Stereo)
        {
            SourceWidth::Stereo
        } else {
            SourceWidth::of_buffer(&samples)
        };
        // Silence cannot establish the pan law for another window.
        let audible = width == SourceWidth::Stereo || samples.iter().any(|&s| s != 0.0);
        if width == SourceWidth::Mono
            && known.is_none()
            && audible
            && !reader.proves_musical_mono(
                &bounds,
                start,
                self.start.saturating_add(self.frames as u64),
            )?
        {
            // The direct graph has no inserts, routes or tails. Check both
            // sides with the same crop and tape reader, in original mix
            // order. A clip in isolation is insufficient: the difference
            // between its channels can cancel against another clip.
            let after = self.start.saturating_add(self.frames as u64);
            'sides: for (mut cursor, stop) in [(0, start), (after, last)] {
                while cursor < stop {
                    if render_cancel::stopped(self.cancel) {
                        return Err(render_cancel::cancelled());
                    }
                    // Do not traverse empty bars one audio block at a time.
                    let Some(next) = bounds
                        .iter()
                        .filter(|&&(from, end, _)| from < stop && end > cursor)
                        .map(|&(from, _, _)| from.max(cursor))
                        .min()
                    else {
                        break;
                    };
                    let frames = (stop - next).min(WIDTH_BLOCK as u64) as usize;
                    #[cfg(test)]
                    {
                        probe_frames = probe_frames.saturating_add(frames);
                    }
                    cursor = next + frames as u64;
                    if prefix.capacity() < frames * 2 {
                        prefix.reserve_exact(frames * 2 - prefix.len());
                    }
                    prefix.resize(frames * 2, 0.0);
                    prefix.fill(0.0);
                    for &(from, end, clip) in &bounds {
                        if from < cursor && end > next {
                            if render_cancel::stopped(self.cancel) {
                                return Err(render_cancel::cancelled());
                            }
                            reader.mix(prefix, next, clip)?;
                        }
                    }
                    width = SourceWidth::of_buffer(prefix);
                    if width == SourceWidth::Stereo {
                        break 'sides;
                    }
                }
            }
        }
        // The source reader opens paths independently of the cache lookup.
        // Refuse the entire pass if that lookup no longer describes its PCM.
        if let Some(expected) = fingerprint
            && fingerprint_with_clips(
                self.project,
                &self.project.tracks[index],
                self.sample_rate,
                self.root,
                clips,
            ) != expected
        {
            return Err("Audio source changed during direct rendering".into());
        }
        let evidence = fingerprint
            .filter(|_| audible || known.is_some())
            .map(|fingerprint| Evidence {
                fingerprint,
                rate: self.sample_rate,
                balance,
                width,
            });
        Ok(Output {
            samples,
            width,
            evidence,
            #[cfg(test)]
            probe_frames,
        })
    }

    pub(super) fn render(&self, workers: usize) -> Result<Vec<Output>, String> {
        if self.skip > self.frames {
            return Err("Invalid clip mix window".into());
        }
        self.frames.checked_mul(2).ok_or("Clip window too long")?;
        let tracks = self.project.tracks.len();
        let count = capacity(workers, tracks);
        let next = AtomicUsize::new(0);
        let shared = linked::Shared::new(tracks, crate::derived_cache::shared().memory_cap());
        let run = || {
            let mut prefix = Vec::new();
            let mut outputs = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= tracks || render_cancel::stopped(self.cancel) {
                    break;
                }
                let output = self.track(index, &mut prefix, &shared);
                let failed = output.is_err();
                outputs.push((index, output));
                if failed {
                    break;
                }
            }
            outputs
        };
        let mut results = std::thread::scope(|scope| {
            let mut threads = Vec::new();
            for _ in 1..count {
                if let Ok(thread) = std::thread::Builder::new().spawn_scoped(scope, run) {
                    threads.push(thread);
                }
            }
            let mut results = run();
            let mut failed = false;
            for thread in threads {
                match thread.join() {
                    Ok(done) => results.extend(done),
                    Err(_) => failed = true,
                }
            }
            if failed {
                Err("Clip window worker failed")
            } else {
                Ok(results)
            }
        })?;
        // All workers are joined. Source preparation may have added media
        // context to a cancellation, or a stopped worker may have no result.
        if render_cancel::stopped(self.cancel) {
            return Err(render_cancel::cancelled());
        }
        results.sort_unstable_by_key(|(i, _)| *i);
        // A worker also stops at a media error. Preserve the earliest such
        // diagnostic even if every worker stopped before the last track.
        let outputs = results
            .into_iter()
            .map(|(_, output)| output)
            .collect::<Result<Vec<_>, _>>()?;
        if outputs.len() != tracks {
            return Err("Missing clip window result".into());
        }
        Ok(outputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_clip_cancelled_pass_cannot_publish_partial_or_muted_results() {
        let mut project = oc_dsl::parse(
            r#"@project "Muted"
  tempo: 120
@audio_clip silent [1:1 - 2:1] | track: tape
  file: "missing.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        project.tracks[0].audio_clips_mut().next().unwrap().muted = true;
        let clips = HashMap::from([("tape", vec![project.audio_clip(0).unwrap()])]);
        let token = CancelToken::new();
        let pass = Pass {
            prior: &[],
            fingerprints: &[],
            project: &project,
            clips: &clips,
            start: 0,
            frames: 16,
            skip: 8,
            sample_rate: 48_000,
            root: None,
            cancel: Some(&token),
        };
        assert_eq!(pass.render(1).unwrap()[0].samples, [0.0; 16]);
        token.cancel();
        assert_eq!(pass.render(1).err().unwrap(), render_cancel::cancelled());
    }

    #[test]
    fn direct_clip_musical_width_proves_only_complete_dual_mono_sources() {
        const RATE: u32 = 32_000;
        for stereo_tail in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut wav = hound::WavWriter::create(
                dir.path().join("voice.wav"),
                hound::WavSpec {
                    channels: 2,
                    sample_rate: RATE,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..8 * RATE {
                let sample = ((i as f32 * 0.07).sin() * 6000.0) as i16;
                wav.write_sample(sample).unwrap();
                wav.write_sample(if stereo_tail && i > 5 * RATE {
                    -sample
                } else {
                    sample
                })
                .unwrap();
            }
            wav.finalize().unwrap();
            let mut project = oc_dsl::parse(
                r#"@project "Width"
  tempo: 120
@audio_clip first [1:1 - 2:1] | track: deck
  file: "voice.wav"
@audio_clip second [2:1 - 5:1] | track: deck
  file: "voice.wav"
@track deck | instrument: audio/clip
"#,
            )
            .unwrap();
            for (i, clip) in project.tracks[0].audio_clips_mut().enumerate() {
                clip.stretch_mode = oc_dsl::ast::StretchMode::Musical;
                clip.stretch = 1.2;
                clip.preserve_formants = false;
                clip.offset_seconds = 2.0 * i as f64;
            }
            let track = |p: &Project| {
                let clips = HashMap::from([("deck", p.tracks[0].audio_clips().collect())]);
                let pass = Pass {
                    prior: &[],
                    fingerprints: &[],
                    project: p,
                    clips: &clips,
                    start: 0,
                    frames: RATE as usize,
                    skip: 0,
                    sample_rate: RATE,
                    root: Some(dir.path()),
                    cancel: None,
                };
                let mut prefix = Vec::new();
                let output = pass.track(0, &mut prefix, &linked::Shared::new(1, 0))?;
                Ok::<_, String>((output, prefix.is_empty()))
            };
            let (out, skipped) = track(&project).unwrap();
            assert!(out.samples.iter().any(|&v| v != 0.0));
            assert_eq!(SourceWidth::of_buffer(&out.samples), SourceWidth::Mono);
            assert_eq!(
                out.width,
                if stereo_tail {
                    SourceWidth::Stereo
                } else {
                    SourceWidth::Mono
                }
            );
            assert_eq!(skipped, !stereo_tail);
            if !stereo_tail {
                // A distinct file, malformed slip or channel delay in the
                // future still requires the ordinary track-wide check.
                project.tracks[0].audio_clips_mut().last().unwrap().file = "missing.wav".into();
                assert!(track(&project).is_err());
                let future = project.tracks[0].audio_clips_mut().last().unwrap();
                future.file = "voice.wav".into();
                future.offset_seconds = f64::NAN;
                assert!(track(&project).is_err());
                let future = project.tracks[0].audio_clips_mut().last().unwrap();
                future.offset_seconds = 2.0;
                future.stereo_offset_seconds = 0.001;
                assert_eq!(track(&project).unwrap().0.width, SourceWidth::Stereo);
            }
        }
    }

    #[test]
    fn direct_clip_worker_budget_bounds_prefix_storage_and_honors_serial() {
        assert_eq!(capacity(1, 10), 1);
        assert_eq!(capacity(12, 3), 3);
        assert_eq!(capacity(12, 10), 8);
        let mut memory = crate::render_memory::PcmBudget::with_limit(64 * 1024 * 1024);
        admit_width_probes(&mut memory, usize::MAX, 1000).unwrap();
        assert!(memory.stereo(1, 1).is_err());
    }
}
