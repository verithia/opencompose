//! Ready-only native media for a disposable audition.

use super::{NativeStateStamps, RenderCache, render_timeline};
use crate::clip_pcm::ClipPcm;
use crate::media_cache::MediaKey;
use crate::resample::ResampleQuality;
use crate::sf2::SoundFont;
use oc_audio::bounded_file::FileStamp;
use oc_dsl::ast::{AudioClip, AudioSourceSlice, Project};
use oc_synth::sampler::SamplePool;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_KIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_KIT_SAMPLES: usize = 64;
const MAX_KIT_LAYERS: usize = 512;
const MAX_SOUNDFONT_BYTES: usize = 256 * 1024 * 1024;
const MAX_CLIP_BYTES: usize = 8 * 1024 * 1024;
const MAX_CLIP_SOURCES: usize = 64;

type ClipSourceKey = (PathBuf, Option<AudioSourceSlice>);

#[derive(Clone)]
pub(crate) struct ClipSource {
    pub(crate) media: MediaKey,
    pub(crate) pcm: ClipPcm,
    native_rate: u32,
    mono: bool,
}

/// The foreground render owns the path admission and the original decode.
pub(crate) struct ForegroundMedia {
    root: Option<PathBuf>,
    kits: Option<SamplePool>,
    clips: HashMap<ClipSourceKey, ClipSource>,
    rate: u32,
    quality: ResampleQuality,
}

impl ForegroundMedia {
    /// Look up the exact source admitted by the foreground render, including
    /// the slice, conversion rate, quality and project root.
    pub(crate) fn clip_source(
        &self,
        path: &Path,
        clip: &AudioClip,
        root: Option<&Path>,
        rate: u32,
        quality: ResampleQuality,
    ) -> Option<&ClipSource> {
        if self.root.as_deref() != root || self.rate != rate {
            return None;
        }
        let source = self.clips.get(&(path.to_owned(), clip.source_slice))?;
        // A native-rate source never passes through a resampling kernel.
        (source.native_rate == rate || self.quality == quality).then_some(source)
    }
}

pub(crate) struct EagerMedia {
    soundfont: Option<(PathBuf, Arc<SoundFont>)>,
    pub(super) kits: Arc<Mutex<SamplePool>>,
    pub(super) stamps: NativeStateStamps,
    root: Option<PathBuf>,
    clips: HashMap<ClipSourceKey, ClipSource>,
}

impl EagerMedia {
    pub(crate) fn try_ready(
        project: &Project,
        soundfont: &Path,
        root: Option<&Path>,
        rate: u32,
        foreground: Option<&ForegroundMedia>,
    ) -> Option<Self> {
        let mut stamps = NativeStateStamps::new();
        let mut kits = SamplePool::ready_kit_pool();
        let needs_soundfont = project.tracks.iter().any(|track| {
            track.preset.is_none()
                && !track.instrument.is_midi_only()
                && !super::spill::is_direct_audio_clip_track(track)
        }) || project
            .presets
            .iter()
            .any(|preset| matches!(preset.source.as_deref(), None | Some("soundfont")));
        let soundfont = if needs_soundfont {
            let (font, stamp) = SoundFont::try_ready_shared(soundfont, MAX_SOUNDFONT_BYTES)?;
            stamps.insert(soundfont.to_owned(), stamp);
            Some((soundfont.to_owned(), font))
        } else {
            None
        };
        if project
            .presets
            .iter()
            .any(|preset| preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID))
        {
            let timeline = render_timeline(project).ok()?;
            let plan = crate::source_lanes::plan(&timeline).ok()?;
            let project = plan.tracks();
            let mut layer_count = 0usize;
            for track in &project.tracks {
                let Some(preset) = project.presets.iter().find(|preset| {
                    Some(preset.name.as_str()) == track.preset.as_deref()
                        && preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID)
                }) else {
                    continue;
                };
                let params =
                    crate::preset::builtin_track_params_untrimmed(project, Some(preset), track);
                let kit = oc_synth::drumkit::kit_from_params(&params, root).ok()?;
                for pad in &kit.pads {
                    for layer in &pad.layers {
                        if layer.sample.as_os_str().is_empty() {
                            continue;
                        }
                        layer_count += 1;
                        if layer_count > MAX_KIT_LAYERS || layer.sample.as_os_str().len() > 4096 {
                            return None;
                        }
                        let source = foreground.filter(|source| source.root.as_deref() == root)?;
                        let stamp = kits.share_kit_layer(
                            source.kits.as_ref()?,
                            &layer.sample,
                            pad.reverse,
                            MAX_KIT_BYTES,
                        )?;
                        if let Some(previous) = stamps.get(&layer.sample) {
                            if *previous != stamp {
                                return None;
                            }
                        } else {
                            if FileStamp::read_path_metadata(&layer.sample).ok()? != stamp {
                                return None;
                            }
                            stamps.insert(layer.sample.clone(), stamp);
                        }
                    }
                }
            }
        }
        let mut clips = HashMap::new();
        for clip in project
            .tracks
            .iter()
            .flat_map(|track| track.audio_clips())
            .filter(|clip| !clip.muted)
        {
            let path = crate::audio_clip::resolve_path(&clip.file, root).ok()?;
            let asset = foreground?.clip_source(
                &path,
                clip,
                root,
                rate,
                crate::resample::render_quality(project),
            )?;
            let key = (path, clip.source_slice);
            let stamp = asset.media.version?;
            if !asset.media.matches_path(&key.0) {
                return None;
            }
            if let Some(previous) = stamps.get(&key.0) {
                if *previous != stamp {
                    return None;
                }
            } else {
                stamps.insert(key.0.clone(), stamp);
            }
            if !crate::stretch::resolve(project, clip, rate, asset.pcm.frames())
                .ok()?
                .is_bypass()
            {
                return None;
            }
            clips.entry(key).or_insert_with(|| asset.clone());
        }
        Some(Self {
            soundfont,
            kits: Arc::new(Mutex::new(kits)),
            stamps,
            root: root.map(Path::to_owned),
            clips,
        })
    }

    pub(super) fn soundfont(&self, path: &Path) -> Option<Arc<SoundFont>> {
        let (saved, font) = self.soundfont.as_ref()?;
        (path == saved).then(|| Arc::clone(font))
    }

    /// Mix an admitted source with the usual placement, fades, envelope and
    /// loop handling. Return whether both channels remain equal for the track.
    pub(super) fn mix_clip(
        &self,
        destination: (u64, &mut [f32]),
        project: &Project,
        clip: &AudioClip,
        rate: u32,
        cancel: Option<&crate::render_cancel::CancelToken>,
    ) -> Result<bool, String> {
        if clip.muted {
            return Ok(true);
        }
        let path = crate::audio_clip::resolve_path(&clip.file, self.root.as_deref())?;
        let source = self
            .clips
            .get(&(path, clip.source_slice))
            .ok_or("Clip media is no longer prepared")?;
        let plan = crate::stretch::resolve(project, clip, rate, source.pcm.frames())?;
        if !plan.is_bypass() {
            return Err("Clip requires additional audio preparation".into());
        }
        let clock =
            crate::audio_clip::SourceClock::from_plan(&plan, rate, clip, source.pcm.frames());
        let placement =
            crate::clip_lane::PlacementMix::new(project, clip, rate, source.pcm.clone(), clock)?;
        let cancellation =
            cancel.map(|cancel| crate::clip_pcm::ClipCancellation::new(cancel.atomic(), &|| false));
        placement.mix_cancellable(
            destination.0,
            destination.1,
            cancellation.unwrap_or_default(),
        )?;
        Ok(source.mono && clip.stereo_offset_seconds == 0.0)
    }
}

impl RenderCache {
    pub(crate) fn take_ready_foreground_media(&mut self) -> Option<crate::eager::CapturedMedia> {
        self.capture_foreground_media = None;
        self.ready_foreground_media.take()
    }

    pub(crate) fn set_eager_media(&mut self, media: EagerMedia) {
        self.eager_media = Some(Arc::new(media));
    }

    pub(super) fn remember_ready_media(
        &mut self,
        project: &Project,
        rate: u32,
        pool: &Mutex<SamplePool>,
    ) {
        let Some(capture) = self.capture_foreground_media.take() else {
            return;
        };
        if !project
            .presets
            .iter()
            .any(|preset| preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID))
            && !project
                .tracks
                .iter()
                .any(|track| track.audio_clips().any(|clip| !clip.muted))
        {
            return;
        }
        self.ready_foreground_media =
            capture.capture(|| self.snapshot_foreground_media(project, rate, pool));
    }

    fn snapshot_foreground_media(
        &self,
        project: &Project,
        rate: u32,
        pool: &Mutex<SamplePool>,
    ) -> Option<ForegroundMedia> {
        let kits = pool
            .try_lock()
            .ok()
            .and_then(|pool| pool.snapshot_kit_samples(MAX_KIT_BYTES, MAX_KIT_SAMPLES));
        let quality = crate::resample::render_quality(project);
        let mut clips = HashMap::new();
        let mut remaining = MAX_CLIP_BYTES;
        for clip in project
            .tracks
            .iter()
            .flat_map(|track| track.audio_clips())
            .filter(|clip| !clip.muted)
            .take(MAX_CLIP_SOURCES)
        {
            let Ok(path) =
                crate::audio_clip::resolve_path(&clip.file, self.resource_root.as_deref())
            else {
                continue;
            };
            if clips.contains_key(&(path.clone(), clip.source_slice)) {
                continue;
            }
            let Some(stamp) = self.native_state_stamps.get(&path) else {
                continue;
            };
            let Some(crate::media_cache::ReadyClipPcm {
                media,
                pcm,
                native_rate,
            }) = crate::media_cache::try_ready_clip_pcm(&path, *stamp, rate, quality, clip)
            else {
                continue;
            };
            let Some(bytes) = remaining.checked_sub(pcm.backing_resident_bytes()) else {
                continue;
            };
            remaining = bytes;
            let mut mono = true;
            if pcm
                .visit(0, pcm.frames(), |_, samples| {
                    mono &= samples
                        .chunks_exact(2)
                        .all(|pair| pair[0].is_finite() && pair[0] == pair[1]);
                })
                .is_err()
            {
                continue;
            }
            clips.insert(
                (path, clip.source_slice),
                ClipSource {
                    media,
                    pcm,
                    native_rate,
                    mono,
                },
            );
        }
        (kits.is_some() || !clips.is_empty()).then_some(ForegroundMedia {
            root: self.resource_root.clone(),
            kits,
            clips,
            rate,
            quality,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_cache::RangeRenderRequest;
    use std::{
        collections::HashMap,
        fs,
        time::{Duration, Instant},
    };

    #[test]
    fn foreground_flac_and_soundfont_feed_a_ready_only_eager_mix() {
        let _slot_tests = crate::eager::MEDIA_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bank = root.join("test.sf2");
        let hit = root.join("hit.flac");
        fs::write(
            &bank,
            include_bytes!("../../tests/fixtures/minimal-test.sf2"),
        )
        .unwrap();
        fs::write(
            &hit,
            include_bytes!("../../tests/fixtures/sampler/tone.flac"),
        )
        .unwrap();
        let score = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset piano | source: soundfont
  program: 0
@kit hits
  pad kick | note: C2
  layer kick | low: 1, high: 127, sample: "hit.flac"
@track keys | preset: piano, instrument: keys/piano
  @phrase first [1:1 - 2:1]
    C4 q
  @phrase later [8:1 - 9:1]
    C4 q
@track drums | preset: hits, instrument: drums/drumkit
  @phrase first [1:1 - 2:1]
    C2 q
"#,
        )
        .unwrap();
        let mut foreground = RenderCache::new();
        foreground.set_resource_root(Some(root.to_owned()));
        let service = crate::eager::EagerAuditions::default();
        service.set_revision(1);
        service.capture_ready_media(1, &mut foreground);
        let window = RangeRenderRequest {
            start_sample: 0,
            end_sample: 8000,
            tracks: None,
            stems: false,
        };
        assert!(EagerMedia::try_ready(&score, &bank, Some(root), 8000, None).is_none());
        let expected = foreground
            .render_audition_range(&score, &bank, 8000, &mut HashMap::new(), window.clone())
            .unwrap();
        let ready = foreground
            .take_ready_foreground_media()
            .expect("shared foreground kit PCM");
        let ready = ready.media();
        assert!(foreground.take_ready_foreground_media().is_none());
        service.capture_ready_media(1, &mut foreground);
        let repeated = foreground
            .render_audition_range(&score, &bank, 8000, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(repeated.cache_hit);
        assert!(foreground.capture_foreground_media.is_none());
        assert!(foreground.take_ready_foreground_media().is_none());
        foreground.mark_all_dirty();
        foreground
            .render_range(&score, &bank, 8000, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(foreground.take_ready_foreground_media().is_none());
        let font = SoundFont::load_shared(&bank).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let media = loop {
            if let Some(media) = EagerMedia::try_ready(&score, &bank, Some(root), 8000, Some(ready))
            {
                break media;
            }
            assert!(
                Instant::now() < deadline,
                "foreground media never became ready"
            );
            std::thread::yield_now();
        };
        assert!(Arc::ptr_eq(&font, &media.soundfont(&bank).unwrap()));
        assert!(EagerMedia::try_ready(&score, &bank, Some(root), 8000, None).is_none());
        let mut snapshot = SamplePool::ready_kit_pool();
        snapshot
            .share_kit_layer(ready.kits.as_ref().unwrap(), &hit, false, MAX_KIT_BYTES)
            .unwrap();
        let foreground_sample = snapshot.kit_layer(&hit, false).unwrap();
        let ready_sample = media.kits.lock().unwrap().kit_layer(&hit, false).unwrap();
        assert!(Arc::ptr_eq(&foreground_sample, &ready_sample));
        let mut eager = RenderCache::new();
        eager.set_resource_root(Some(root.to_owned()));
        eager.set_eager_pcm_budget(96 * 1024 * 1024);
        eager.set_eager_media(media);
        let result = eager
            .render_audition_range(&score, &bank, 8000, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(expected.audio.iter().any(|sample| sample.abs() > 0.001));
        assert_eq!(result.audio, expected.audio);
        assert!(eager.retain_eager_audition(8 * 1024 * 1024));
        assert!(eager.eager_media.is_none());
        let replaced = root.join("replacement.flac");
        fs::copy(&hit, &replaced).unwrap();
        fs::rename(replaced, hit).unwrap();
        assert!(EagerMedia::try_ready(&score, &bank, Some(root), 8000, Some(ready)).is_none());
        assert!(
            !eager
                .has_cached_audition_range(&score, &bank, 8000, &window)
                .unwrap()
        );
    }

    #[test]
    fn resident_clip_retains_foreground_authority_and_placement() {
        let _slot_tests = crate::eager::MEDIA_TESTS.lock().unwrap();
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("hit.wav");
        let bank = Path::new("unused.sf2");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for sample in 0..8_000 {
            writer.write_sample((sample * 3) as i16).unwrap();
        }
        writer.finalize().unwrap();
        let mut project = oc_dsl::parse(
            r#"@project "Ready clip"
  tempo: 120
@audio_clip hit [1:1 - 2:1] | track: tape
  file: "hit.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        let clip = project.audio_clip_mut(0).unwrap();
        clip.offset_seconds = 0.125;
        clip.loop_seconds = 0.5;
        clip.fade_in_seconds = 0.1;
        clip.reverse = true;
        project.tracks[0].mix.pan = 0.25;
        let window = RangeRenderRequest {
            start_sample: 200,
            end_sample: 4_400,
            tracks: None,
            stems: false,
        };
        let cache = crate::media_cache::shared();
        let _resident = cache.decoded(&path).unwrap();
        assert!(EagerMedia::try_ready(&project, bank, Some(root), RATE, None).is_none());

        let deadline = Instant::now() + Duration::from_secs(2);
        let service = crate::eager::EagerAuditions::default();
        service.set_revision(1);
        let (expected, foreground) = loop {
            let mut cache = RenderCache::new();
            cache.set_resource_root(Some(root.to_owned()));
            service.capture_ready_media(1, &mut cache);
            let expected = cache
                .render_audition_range(&project, bank, RATE, &mut HashMap::new(), window.clone())
                .unwrap();
            if let Some(media) = cache.take_ready_foreground_media() {
                break (expected, media);
            }
            assert!(
                Instant::now() < deadline,
                "the resident clip was never captured"
            );
            std::thread::yield_now();
        };
        let decodes = cache.decodes_for(&path);
        let media =
            EagerMedia::try_ready(&project, bank, Some(root), RATE, Some(foreground.media()))
                .unwrap();
        let mut eager = RenderCache::new();
        eager.set_resource_root(Some(root.to_owned()));
        eager.set_eager_pcm_budget(96 * 1024 * 1024);
        eager.set_eager_media(media);
        let result = eager
            .render_audition_range(&project, bank, RATE, &mut HashMap::new(), window.clone())
            .unwrap();
        assert!(expected.audio.iter().any(|sample| sample.abs() > 0.001));
        assert_eq!(result.audio, expected.audio);
        assert_eq!(cache.decodes_for(&path), decodes);
        assert!(eager.retain_eager_audition(8 * 1024 * 1024));

        let replacement = root.join("replacement.wav");
        fs::copy(&path, &replacement).unwrap();
        let _new_resident = cache.decoded(&replacement).unwrap();
        let mut changed = project.clone();
        changed.audio_clip_mut(0).unwrap().file = "replacement.wav".into();
        assert!(
            EagerMedia::try_ready(&changed, bank, Some(root), RATE, Some(foreground.media()))
                .is_none()
        );
        fs::rename(replacement, path).unwrap();
        assert!(
            !eager
                .has_cached_audition_range(&project, bank, RATE, &window)
                .unwrap()
        );
    }

    #[test]
    fn absolute_clip_stream_reuses_only_the_document_foreground_capture() {
        let _slot_tests = crate::eager::MEDIA_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hit.flac");
        fs::write(
            &path,
            include_bytes!("../../tests/fixtures/sampler/tone.flac"),
        )
        .unwrap();
        let mut project = oc_dsl::parse(
            "@project\n  tempo: 120\n@audio_clip hit [1:1 - 2:1] | track: tape\n  file: \"hit.flac\"\n@track tape | instrument: audio/clip\n",
        )
        .unwrap();
        project.audio_clip_mut(0).unwrap().file = path.to_str().unwrap().into();
        let pcm = crate::media_cache::shared().decoded(&path).unwrap();
        let rate = pcm.sample_rate();
        let bank = Path::new("unused.sf2");
        let window = RangeRenderRequest {
            start_sample: 0,
            end_sample: 4096,
            tracks: None,
            stems: false,
        };
        let service = crate::eager::EagerAuditions::default();
        let cancel = crate::render_cancel::CancelToken::new();
        service.set_revision(1);
        assert!(matches!(
            service.prepare_clip_stream(project.clone(), rate, None, &cancel),
            Err(crate::eager::EagerRefusal::Media)
        ));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut prepared = loop {
            let mut cache = RenderCache::new();
            service.capture_ready_media(1, &mut cache);
            cache
                .render_audition_range(&project, bank, rate, &mut HashMap::new(), window.clone())
                .unwrap();
            service.remember_ready_media(&mut cache);
            if let Ok(prepared) = service.prepare_clip_stream(project.clone(), rate, None, &cancel)
            {
                break prepared;
            }
            assert!(
                Instant::now() < deadline,
                "foreground clip was never captured"
            );
            std::thread::yield_now();
        };
        assert!(!prepared.media.requires_project_root());
        assert!(prepared.media.is_current());
        let mut tracks = vec![vec![0.0; 8192]];
        assert!(prepared.lanes.ready_for(0, 4096).unwrap());
        prepared.lanes.mix_prepared(0, &mut tracks).unwrap();
        let expected = pcm.read_window(0..4096).unwrap();
        assert!(expected.iter().any(|sample| sample.abs() > 0.001));
        assert_eq!(tracks[0], expected);

        let mut sliced = project.clone();
        sliced.audio_clip_mut(0).unwrap().source_slice = Some(AudioSourceSlice {
            range: None,
            reverse: true,
        });
        assert!(
            service
                .prepare_clip_stream(sliced, rate, None, &cancel)
                .is_err()
        );
        assert!(
            service
                .prepare_clip_stream(project.clone(), 8_000, None, &cancel)
                .is_err()
        );
        let replacement = dir.path().join("replacement.flac");
        fs::copy(&path, &replacement).unwrap();
        fs::remove_file(&path).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert!(!prepared.media.is_current());
        assert!(
            service
                .prepare_clip_stream(project, rate, None, &cancel)
                .is_err()
        );
    }
}
