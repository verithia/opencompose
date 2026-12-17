//! Prepare a bounded vocal contribution on the media worker using the same
//! bake and sample mix as offline rendering.
use super::*;
use crate::{audio_clip, vocal_harmony, vocal_tune};
use std::sync::Mutex;

// A replaced project's worker can still finish the current synchronous
// bake. Admit only one live bake's working buffers across all those workers.
static LIVE_VOCAL_WORK: Mutex<()> = Mutex::new(());

pub(super) struct ReferenceMedia {
    path: std::path::PathBuf,
    key: MediaKey,
}

impl ReferenceMedia {
    fn capture(clip: &AudioClip, root: Option<&Path>) -> Result<Self, String> {
        let path = audio_clip::media_path(clip, root)?;
        let key = crate::media_cache::media_key(&path)?;
        Ok(Self { path, key })
    }

    pub(super) fn current(&self) -> bool {
        crate::media_cache::media_key(&self.path).is_ok_and(|key| key == self.key)
    }
}

pub(super) fn is_bound(project: &Project, clip: &AudioClip) -> bool {
    vocal_tune::tune_for_clip(project, clip).is_some()
        || vocal_harmony::harmony_for_clip(project, clip).is_some()
}

fn bounded_range(
    project: &Project,
    clip: &AudioClip,
    rate: u32,
    memory_cap: usize,
) -> Result<(u64, usize), String> {
    let (start, frames) = audio_clip::range_frames(project, clip, rate)?;
    // The bake needs complete contiguous lead and reference windows. Cap each
    // at the configured PCM budget and the same duration as source decoding.
    let max_frames = (memory_cap / (2 * size_of::<f32>())) as u64;
    if frames > max_frames || frames > audio_clip::MAX_CLIP_SECONDS * u64::from(rate) {
        return Err(format!(
            "audio clip '{}': live vocal window exceeds the media duration or {} byte PCM budget",
            clip.name, memory_cap
        ));
    }
    Ok((start, frames as usize))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    cache: &MediaCache,
    derived: &DerivedCache,
    project: &Project,
    clip: &AudioClip,
    track: usize,
    rate: u32,
    root: Option<&Path>,
    cancellation: ClipCancellation<'_>,
) -> Result<ClipLane, ClipPreparationError> {
    cancellation.check()?;
    let (start, frames) = bounded_range(project, clip, rate, derived.memory_cap())?;
    let reference = vocal_tune::tune_for_clip(project, clip)
        .and_then(|tune| tune.reference.as_deref())
        .map(|name| {
            let reference = project
                .audio_clips()
                .into_iter()
                .find(|clip| clip.name == name)
                .ok_or_else(|| {
                    format!(
                        "audio clip '{}': missing vocal reference '{name}'",
                        clip.name
                    )
                })?;
            bounded_range(project, reference, rate, derived.memory_cap())?;
            ReferenceMedia::capture(reference, root)
        })
        .transpose()?;
    let media = ReferenceMedia::capture(clip, root)?;
    let check_inputs = || {
        cancellation.check()?;
        if !media.current() || reference.as_ref().is_some_and(|item| !item.current()) {
            return Err(format!(
                "audio clip '{}': media changed during vocal preparation",
                clip.name
            )
            .into());
        }
        cancellation.check()?;
        Ok::<(), ClipPreparationError>(())
    };
    let _permit = cancellation.lock(&LIVE_VOCAL_WORK)?;
    check_inputs()?;
    let mut samples = vec![0.0; frames * 2];
    audio_clip::mix_into_track_at(
        cache,
        derived,
        (start, &mut samples),
        project,
        clip,
        rate,
        root,
    )?;
    check_inputs()?;
    let pcm = ClipPcm::Resident(Arc::new(samples));
    let pin = derived.pin_playback(&pcm, cancellation)?;
    let samples = pcm.pinned(pin.as_deref());

    // The shared mixer already applied the source window, fades and gain.
    // Preserve the timeline origin but play the resulting PCM at unity.
    let mut baked = clip.clone();
    baked.offset_seconds = 0.0;
    baked.stereo_offset_seconds = 0.0;
    baked.gain_db = 0.0;
    baked.fade_in_seconds = 0.0;
    baked.fade_out_seconds = 0.0;
    baked.crossfade_seconds = 0.0;
    baked.invert = false;
    baked.reverse = false;
    baked.loop_seconds = 0.0;
    baked.gain_envelope.clear();
    let mut lane = ClipLane::from_samples(
        project,
        &baked,
        track,
        rate,
        media.key,
        samples,
        audio_clip::SourceClock::bypass(rate),
    )?;
    lane.playback_pin = pin;
    lane.vocal_reference = reference;
    Ok(lane)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting_vocal_job(change: impl FnOnce(&Path, &AtomicBool)) -> (bool, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // File identity checks only need present files. If the job gets as
        // far as decoding before the permit, this invalid data fails.
        for name in ["lead.wav", "guide.wav"] {
            std::fs::write(root.join(name), b"not PCM").unwrap();
        }
        let project = oc_dsl::authored::parse(
            r#"@clip lead | sample: "lead.wav"
  tune: | reference: guide
@clip guide | sample: "guide.wav"
@track vocals
  clip: lead [1q - 3q]
  clip: guide [1q - 3q]
"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        let flag = AtomicBool::new(false);
        let permit = LIVE_VOCAL_WORK.lock().unwrap();
        let (entered, waiting) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let bound = Duration::from_secs(5);
        std::thread::scope(|scope| {
            let flag = &flag;
            scope.spawn(move || {
                let polls = Cell::new(0);
                let preempt = || {
                    polls.set(polls.get() + 1);
                    // The first poll admits entry, and the second occurs
                    // after source identities have been captured.
                    if polls.get() == 2 {
                        entered.send(()).unwrap();
                    }
                    false
                };
                let result = prepare(
                    crate::media_cache::shared(),
                    crate::derived_cache::shared(),
                    &project,
                    project.audio_clip(0).unwrap(),
                    0,
                    48_000,
                    Some(root),
                    ClipCancellation::new(flag, &preempt),
                );
                finished.send(result.err().map(String::from)).unwrap();
            });
            let reached = waiting.recv_timeout(bound);
            if reached.is_ok() {
                change(root, flag);
            }
            let early = if flag.load(Ordering::Acquire) {
                result.recv_timeout(bound).ok()
            } else {
                result.try_recv().ok()
            };
            drop(permit);
            reached.expect("the vocal worker should wait for the permit");
            let finished_while_waiting = early.is_some();
            let error = early.unwrap_or_else(|| result.recv_timeout(bound).unwrap());
            (
                finished_while_waiting,
                error.expect("preparation should fail before decoding"),
            )
        })
    }

    #[test]
    fn cancelled_live_vocal_job_exits_while_another_job_holds_the_permit() {
        let (finished_while_waiting, error) = waiting_vocal_job(|_, flag| {
            flag.store(true, Ordering::Release);
        });
        assert!(finished_while_waiting);
        assert_eq!(error, "Audio clip preparation cancelled");
    }

    #[test]
    fn waiting_live_vocal_job_rechecks_lead_and_guide_before_decoding() {
        for name in ["lead.wav", "guide.wav"] {
            let (finished_while_waiting, error) = waiting_vocal_job(|root, _| {
                let staged = root.join("replacement.wav");
                std::fs::write(&staged, b"different media version").unwrap();
                std::fs::rename(staged, root.join(name)).unwrap();
            });
            assert!(!finished_while_waiting);
            assert!(
                error.contains("media changed during vocal preparation"),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn authored_vocal_live_chunks_match_the_offline_bake_after_gains_and_fades() {
        const RATE: u32 = 48_000;
        let dir = tempfile::tempdir().unwrap();
        let samples: Vec<_> = (0..RATE)
            .flat_map(|frame| {
                let phase = std::f32::consts::TAU * 220.0 * frame as f32 / RATE as f32;
                [phase.sin() * 0.25; 2]
            })
            .collect();
        crate::wav::write_stereo_f32_wav(dir.path().join("take.wav"), &samples, RATE).unwrap();

        let authored = oc_dsl::authored::parse(
            r#"@clip lead | sample: "take.wav", gain: -2dB
  tune: | snap: off, amount: 0%
  harmony: | interval: 2, vol: -6dB, pan: 0.6
@track vocals
  clip: lead [1q - 3q], fade_in: 10ms, trim: -3dB
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let clip = project.audio_clip(0).unwrap();
        let (start, frames) = bounded_range(
            &project,
            clip,
            RATE,
            crate::derived_cache::shared().memory_cap(),
        )
        .unwrap();
        let lanes = ClipLanes::load(&project, RATE, Some(dir.path())).unwrap();
        let lane = lanes.get(0).unwrap();
        let mut expected = vec![0.0; frames * 2];
        audio_clip::mix_into_track_at(
            crate::media_cache::shared(),
            crate::derived_cache::shared(),
            (start, &mut expected),
            &project,
            clip,
            RATE,
            Some(dir.path()),
        )
        .unwrap();
        let mut actual = vec![0.0; expected.len()];
        for (index, chunk) in actual.chunks_mut(194).enumerate() {
            lane.mix_into(start + index as u64 * 97, chunk).unwrap();
        }
        assert!(expected.iter().any(|sample| sample.abs() > 0.05));
        assert!(
            expected
                .iter()
                .zip(actual)
                .all(|(offline, live)| (offline - live).abs() < 1e-7)
        );
    }

    #[test]
    fn live_vocal_window_limit_is_checked_before_opening_media() {
        let project = oc_dsl::authored::parse(
            r#"@clip lead | sample: "missing.wav"
  tune: | snap: off, amount: 0%
@track vocals
  clip: lead [1q - 101q]
"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        let derived = DerivedCache::new(None, 48_000 * 8, 0);
        let Err(error) = ClipLanes::load_with_caches(
            crate::media_cache::shared(),
            &derived,
            &project,
            48_000,
            None,
        ) else {
            panic!("the long live window must be refused");
        };
        assert!(error.contains("live vocal window exceeds"), "{error}");
    }
}
