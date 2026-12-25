//! Private, resident media for a disposable clip producer.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oc_audio::bounded_file::{BoundedRegularFile, FileStamp};
use oc_dsl::ast::{AudioClip, Project};

use super::{EagerAuditions, EagerRefusal};
use crate::audio_clip::SourceClock;
use crate::clip_lane::{ClipLane, ClipLanes};
use crate::clip_pcm::{ClipCancellation, ClipPcm};
use crate::media_cache::{MediaCache, MediaKey, source_window};
use crate::render_cache::ForegroundMedia;
use crate::render_cancel::CancelToken;

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_NATIVE_FRAMES: usize = 384_000;
const MAX_PROJECT_FRAMES: usize = 240_000;

/// A privately prepared score and the exact clip lanes to install with it.
pub struct PreparedClipStream {
    pub project: Project,
    pub lanes: ClipLanes,
    pub media: ClipMediaWitness,
}

/// The saved project directory already authorized and pinned by the caller.
#[derive(Clone, Copy)]
pub struct ClipResourceRoot<'a> {
    pub path: &'a Path,
    pub directory: &'a File,
}

/// The source version used by a prepared clip producer.
#[derive(Default)]
pub struct ClipMediaWitness(Option<SampleVersion>);

struct SampleVersion {
    authored_path: PathBuf,
    key: MediaKey,
    requires_project_root: bool,
}

impl ClipMediaWitness {
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Whether this producer opened its source under the pinned project folder.
    pub fn requires_project_root(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|sample| sample.requires_project_root)
    }

    /// Requalify at publication and promotion with metadata for the admitted
    /// path. The callback and the parked producer never run this check.
    pub fn is_current(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|sample| sample.key.matches_path(&sample.authored_path))
    }
}

impl EagerAuditions {
    /// Prepare a disposable native score and optionally its single sample.
    /// Only local files under a pinned root can be opened speculatively.
    pub fn prepare_clip_stream(
        &self,
        project: Project,
        sample_rate: u32,
        root: Option<ClipResourceRoot<'_>>,
        cancel: &CancelToken,
    ) -> Result<PreparedClipStream, EagerRefusal> {
        let foreground = self.shared.state().media.clone();
        prepare(
            crate::media_cache::shared(),
            project,
            sample_rate,
            root,
            foreground.as_deref().map(|media| &media.value),
            cancel,
        )
    }
}

fn prepare(
    cache: &MediaCache,
    mut project: Project,
    sample_rate: u32,
    root: Option<ClipResourceRoot<'_>>,
    foreground: Option<&ForegroundMedia>,
    cancel: &CancelToken,
) -> Result<PreparedClipStream, EagerRefusal> {
    if cancel.is_cancelled()
        || !super::admit::clip_stream(
            &mut project,
            sample_rate,
            crate::loudness::ready_native_trim,
        )
    {
        return Err(EagerRefusal::Score);
    }

    let (lanes, media) = match project.audio_clips().as_slice() {
        [] => (ClipLanes::default(), ClipMediaWitness::default()),
        [clip] => prepare_single(cache, &project, clip, sample_rate, root, foreground, cancel)?,
        _ => return Err(EagerRefusal::Media),
    };
    let project = crate::block_source::prepare_project(&project, root.map(|root| root.path))
        .map_err(|_| EagerRefusal::Score)?;
    if cancel.is_cancelled() || !media.is_current() {
        return Err(EagerRefusal::Media);
    }
    Ok(PreparedClipStream {
        project,
        lanes,
        media,
    })
}

fn prepare_single(
    cache: &MediaCache,
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<ClipResourceRoot<'_>>,
    foreground: Option<&ForegroundMedia>,
    cancel: &CancelToken,
) -> Result<(ClipLanes, ClipMediaWitness), EagerRefusal> {
    use EagerRefusal::{Media, Score};
    let track = ClipLanes::destination(project, clip).map_err(|_| Score)?;
    if clip.muted {
        return Ok((
            ClipLanes::from_resident_lane(ClipLane::muted(clip, track)),
            ClipMediaWitness::default(),
        ));
    }
    let quality = crate::resample::live_quality(project);
    let path = Path::new(&clip.file);
    if path.is_absolute()
        && let Some(source) = foreground.and_then(|media| {
            media.clip_source(path, clip, root.map(|root| root.path), sample_rate, quality)
        })
        && source.pcm.is_resident()
        && source.pcm.frames() <= MAX_PROJECT_FRAMES
        && source.pcm.backing_resident_bytes() <= MAX_NATIVE_FRAMES * 8
        && let Ok(plan) = crate::stretch::resolve(project, clip, sample_rate, source.pcm.frames())
        && plan.is_bypass()
    {
        let clock = SourceClock::from_plan(&plan, sample_rate, clip, source.pcm.frames());
        let version = SampleVersion {
            authored_path: path.to_owned(),
            key: source.media.clone(),
            requires_project_root: false,
        };
        return finish_lane(
            project,
            clip,
            track,
            sample_rate,
            version,
            source.pcm.clone(),
            clock,
        );
    }
    let root = root
        .filter(|root| root.path.as_os_str().len() <= 4096)
        .ok_or(Media)?;
    let canonical = root.path.canonicalize().map_err(|_| Media)?;
    let authored_path =
        crate::audio_clip::resolve_path(&clip.file, Some(root.path)).map_err(|_| Media)?;
    let relative = authored_path
        .strip_prefix(root.path)
        .or_else(|_| authored_path.strip_prefix(&canonical))
        .map_err(|_| Media)?;
    let path = canonical.join(relative);
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("flac"))
    {
        return Err(Media);
    }
    let cancellation = ClipCancellation::new(cancel.atomic(), &|| false);
    cancellation.check().map_err(|_| Media)?;
    let file = BoundedRegularFile::open_beneath_directory(
        &canonical,
        root.directory,
        relative,
        MAX_FILE_BYTES,
    )
    .map_err(|_| Media)?;
    let stamp = FileStamp::read(file.handle()).map_err(|_| Media)?;
    let key = MediaKey::from_stamp(path, stamp);
    let decoded = cache
        .eager_decoded(&key, MAX_NATIVE_FRAMES, || {
            let (bytes, handle) = file.read_with_handle().ok()?;
            if FileStamp::read(&handle).ok() != Some(stamp) {
                return None;
            }
            crate::audio_clip::decode_eager_sample(
                &key.path,
                bytes,
                MAX_NATIVE_FRAMES,
                cancellation,
            )
            .ok()
        })
        .ok_or(Media)?;
    let native_rate = decoded.sample_rate;
    let native_frames = decoded.frames();
    crate::stretch::validate_source_anchors(clip, native_rate, native_frames).map_err(|_| Media)?;
    let (window, frames) =
        source_window(native_rate, native_frames, clip.source_slice, sample_rate)
            .map_err(|_| Media)?;
    let plan = crate::stretch::resolve(project, clip, sample_rate, frames).map_err(|_| Media)?;
    let bypass = plan.is_bypass();
    if frames > MAX_PROJECT_FRAMES
        || (!bypass
            && (!plan.is_linked()
                || plan.pitch_rate != 0
                || plan.preserve_formants
                || plan.formant_cents != 0.0
                || !plan.warp.is_empty()
                || plan.output_frames(frames, sample_rate) > MAX_PROJECT_FRAMES))
    {
        return Err(Media);
    }
    let pcm = ClipPcm::Resident(decoded.samples);
    let pcm = match window {
        Some(window) => ClipPcm::Selected(Arc::new(pcm), window),
        None => pcm,
    };
    let pcm = if native_rate == sample_rate {
        pcm
    } else {
        ClipPcm::Resident(Arc::new(
            crate::resample::resample_pcm_window(
                &pcm,
                native_rate,
                sample_rate,
                quality,
                0..frames,
                cancellation,
            )
            .map_err(|_| Media)?,
        ))
    };
    let pcm = if bypass {
        pcm
    } else {
        let input = pcm.bake_input(cancellation).map_err(|_| Media)?;
        ClipPcm::Resident(Arc::new(
            plan.bake_cancellable(&input, sample_rate, quality, cancellation)
                .map_err(|_| Media)?,
        ))
    };
    let clock = SourceClock::from_plan(&plan, sample_rate, clip, frames);
    let version = SampleVersion {
        authored_path,
        key,
        requires_project_root: true,
    };
    finish_lane(project, clip, track, sample_rate, version, pcm, clock)
}

fn finish_lane(
    project: &Project,
    clip: &AudioClip,
    track: usize,
    sample_rate: u32,
    version: SampleVersion,
    pcm: ClipPcm,
    clock: SourceClock,
) -> Result<(ClipLanes, ClipMediaWitness), EagerRefusal> {
    let lane = ClipLane::from_samples(
        project,
        clip,
        track,
        sample_rate,
        version.key.clone(),
        pcm,
        clock,
    )
    .map_err(|_| EagerRefusal::Media)?;
    Ok((
        ClipLanes::from_resident_lane(lane),
        ClipMediaWitness(Some(version)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn pin(root: &Path) -> File {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        options.open(root).unwrap()
    }

    fn project(file: &str) -> Project {
        let mut project = oc_dsl::parse(
            "@project\n  tempo: 120\n@audio_clip hit [1:1 - 2:1] | track: tape\n  file: \"hit.wav\"\n@track tape | instrument: audio/clip\n",
        )
        .unwrap();
        project.audio_clip_mut(0).unwrap().file = file.into();
        project
    }

    fn wav(path: &Path, frames: usize) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 8_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for frame in 0..frames {
            writer.write_sample((frame * 3) as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn cold_local_samples_match_foreground_mix_and_qualify_the_source_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let directory = pin(root);
        let authority = ClipResourceRoot {
            path: root,
            directory: &directory,
        };
        let cache = MediaCache::new(None, MAX_FILE_BYTES, 0);
        wav(&root.join("hit.wav"), 8_000);
        fs::write(
            root.join("hit.flac"),
            include_bytes!("../../tests/fixtures/sampler/tone.flac"),
        )
        .unwrap();
        for file in ["hit.wav", "hit.flac"] {
            let mut score = project(file);
            let clip = score.audio_clip_mut(0).unwrap();
            clip.reverse = true;
            clip.loop_seconds = 0.125;
            clip.fade_in_seconds = 0.02;
            clip.source_slice = Some(oc_dsl::ast::AudioSourceSlice {
                range: None,
                reverse: true,
            });
            if file == "hit.wav" {
                clip.stretch = 1.25;
                clip.stretch_mode = oc_dsl::ast::StretchMode::Varispeed;
            }
            let mut eager = prepare(
                &cache,
                score.clone(),
                16_000,
                Some(authority),
                None,
                &CancelToken::new(),
            )
            .unwrap();
            assert!(!eager.media.is_empty());
            assert!(eager.media.is_current());
            let foreground = ClipLanes::load_with_caches(
                &MediaCache::new(None, MAX_FILE_BYTES, 0),
                &crate::derived_cache::DerivedCache::new(None, MAX_FILE_BYTES, 0),
                &score,
                16_000,
                Some(root),
            )
            .unwrap();
            let mut expected = vec![0.0; 4096];
            foreground
                .get(0)
                .unwrap()
                .mix_into(0, &mut expected)
                .unwrap();
            let mut actual = vec![vec![0.0; expected.len()]];
            assert!(eager.lanes.ready_for(0, 2048).unwrap());
            eager.lanes.mix_prepared(0, &mut actual).unwrap();
            assert!(expected.iter().any(|sample| sample.abs() > 0.001));
            assert_eq!(actual[0], expected);

            let replacement = root.join("replacement");
            let path = root.join(file);
            fs::copy(&path, &replacement).unwrap();
            fs::remove_file(&path).unwrap();
            fs::rename(replacement, path).unwrap();
            assert!(!eager.media.is_current());
        }
    }

    #[test]
    fn speculative_sample_admission_requires_authority_and_refuses_large_or_cancelled_reads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        let directory = pin(&root);
        let authority = ClipResourceRoot {
            path: &root,
            directory: &directory,
        };
        let cancel = CancelToken::new();
        let service = EagerAuditions::default();
        let refused = |file: &str, root: Option<ClipResourceRoot<'_>>| {
            assert!(matches!(
                service.prepare_clip_stream(project(file), 8_000, root, &cancel),
                Err(EagerRefusal::Media)
            ));
        };
        let outside = dir.path().join("outside.wav");
        wav(&outside, 8_000);
        refused(outside.to_str().unwrap(), Some(authority));
        refused("../outside.wav", Some(authority));
        refused("hit.wav", None);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("link.wav")).unwrap();
            refused("link.wav", Some(authority));
            std::os::unix::fs::symlink(dir.path(), root.join("nested")).unwrap();
            refused("nested/outside.wav", Some(authority));
        }
        fs::File::create(root.join("oversized.wav"))
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        refused("oversized.wav", Some(authority));
        wav(&root.join("too-many-frames.wav"), MAX_NATIVE_FRAMES + 1);
        refused("too-many-frames.wav", Some(authority));
        let elsewhere = ClipResourceRoot {
            path: dir.path(),
            directory: &directory,
        };
        refused("outside.wav", Some(elsewhere));
        wav(&root.join("hit.wav"), 8_000);
        cancel.cancel();
        assert!(
            service
                .prepare_clip_stream(project("hit.wav"), 8_000, Some(authority), &cancel)
                .is_err()
        );
    }

    #[test]
    fn rearming_reuses_only_the_current_resident_decode() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let directory = pin(root);
        let authority = ClipResourceRoot {
            path: root,
            directory: &directory,
        };
        let path = root.join("hit.wav");
        wav(&path, 8_000);
        let cache = MediaCache::new(None, MAX_FILE_BYTES, 0);
        let project = project("hit.wav");
        let cancel = CancelToken::new();
        let prepare = || {
            prepare_single(
                &cache,
                &project,
                project.audio_clip(0).unwrap(),
                8_000,
                Some(authority),
                None,
                &cancel,
            )
            .unwrap()
            .1
        };
        let first = prepare();
        assert!(first.is_current());
        assert!(prepare().is_current());
        assert_eq!(cache.decodes_for(&path), 1);
        wav(&path, 4_000);
        assert!(!first.is_current());
        assert!(prepare().is_current());
        assert_eq!(cache.decodes_for(&path), 2);
    }
}
