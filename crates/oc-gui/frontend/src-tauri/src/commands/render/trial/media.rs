//! Read exact local media under the project directory's existing authority.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use oc_audio::bounded_file::{BoundedRegularFile, FileStamp};
use oc_dsl::{ast::Project, media::MediaKind, source_map::SourceOwner};
use oc_engine::{render_cache::TapDependencies, render_cancel::CancelToken};
use sha2::{Digest, Sha256};

use super::{check_cancel, unverifiable};
use crate::{commands::shared::ProjectMedia, state::clip_document::Issue};

const MAX_FILES: usize = 32;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
struct FileEvidence {
    sha256: String,
    stamp: FileStamp,
}

pub(crate) struct Media(BTreeMap<String, FileEvidence>);

pub(crate) struct Copies {
    // The private directory is scoped to the comparison. No audition result
    // holds a path into the workspace or this directory.
    _directory: tempfile::TempDir,
    files: BTreeMap<String, (PathBuf, FileEvidence)>,
}

fn changed() -> Issue {
    Issue::refusal(
        "trial.media_changed",
        "A linked trial source changed or lost access. Prepare a fresh trial.",
    )
}

pub(super) fn paths(project: &Project) -> Result<BTreeSet<String>, Issue> {
    let mut paths = BTreeSet::new();
    for item in oc_dsl::media::declarations(project) {
        let path = Path::new(&item.path);
        if item.kind != MediaKind::File
            || item.optional
            || !matches!(item.subject.owner, SourceOwner::AudioClip(_))
            || !path
                .components()
                .all(|p| matches!(p, std::path::Component::Normal(_)))
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        {
            return Err(unverifiable(
                "Trials support direct WAV media inside the open project's directory.",
            ));
        }
        paths.insert(item.path);
    }
    Ok(paths)
}

fn open(media: &ProjectMedia, path: &str, budget: usize) -> Result<BoundedRegularFile, Issue> {
    // Destination admission can recover an existing directory grant on demand.
    // The actual read uses that same pinned authority and rejects symlinks.
    let _ = media.root().ok_or_else(changed)?;
    let root = media.clip_resource_root().ok_or_else(changed)?;
    BoundedRegularFile::open_beneath_directory(root.path, root.directory, Path::new(path), budget)
        .map_err(|_| changed())
}

fn read(
    media: &ProjectMedia,
    path: &str,
    remaining: &mut usize,
) -> Result<(Vec<u8>, FileEvidence), Issue> {
    let file = open(media, path, *remaining)?;
    let stamp = FileStamp::read(file.handle()).map_err(|_| changed())?;
    let (bytes, handle) = file.read_with_handle().map_err(|_| changed())?;
    if FileStamp::read(&handle).ok() != Some(stamp) {
        return Err(changed());
    }
    let mut reader = hound::WavReader::new(std::io::Cursor::new(&bytes))
        .map_err(|_| unverifiable("A trial source is not a supported PCM or float WAV."))?;
    let spec = reader.spec();
    // Check the chunk's declared frame count against the actual container
    // before the engine can allocate for it.
    let frame_bytes = usize::from(spec.bits_per_sample.div_ceil(8)) * usize::from(spec.channels);
    let frames = reader.duration() as usize;
    if !(1..=2).contains(&spec.channels)
        || super::check_rate(spec.sample_rate).is_err()
        || !(8..=32).contains(&spec.bits_per_sample)
        || frames
            .checked_mul(frame_bytes)
            .is_none_or(|data| data > bytes.len())
        || frames == 0
        || reader.seek(reader.duration() - 1).is_err()
    {
        return Err(unverifiable(
            "A trial WAV has unsupported or inconsistent frame geometry.",
        ));
    }
    *remaining = remaining
        .checked_sub(bytes.len())
        .ok_or_else(|| unverifiable("Trial WAV sources exceed the 32 MiB total limit."))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    Ok((bytes, FileEvidence { sha256, stamp }))
}

impl Media {
    pub(crate) fn capture(
        media: &ProjectMedia,
        paths: BTreeSet<String>,
        cancel: &CancelToken,
    ) -> Result<Self, Issue> {
        if paths.len() > MAX_FILES {
            return Err(unverifiable("Trials support up to 32 linked WAVs."));
        }
        let mut files = BTreeMap::new();
        let mut remaining = MAX_BYTES;
        for path in paths {
            check_cancel(cancel)?;
            let (_, proof) = read(media, &path, &mut remaining)?;
            files.insert(path, proof);
        }
        let proof = Self(files);
        proof.check_stamps(media)?;
        Ok(proof)
    }

    pub(crate) fn verify(&self, media: &ProjectMedia, cancel: &CancelToken) -> Result<(), Issue> {
        self.read_again(media, cancel, |_, _, _| Ok(()))
    }

    fn read_again(
        &self,
        media: &ProjectMedia,
        cancel: &CancelToken,
        mut visit: impl FnMut(&str, Vec<u8>, FileEvidence) -> Result<(), Issue>,
    ) -> Result<(), Issue> {
        let mut remaining = MAX_BYTES;
        for (path, expected) in &self.0 {
            check_cancel(cancel)?;
            let (bytes, actual) = read(media, path, &mut remaining).map_err(|_| changed())?;
            if &actual != expected {
                return Err(changed());
            }
            visit(path, bytes, actual)?;
        }
        self.check_stamps(media)?;
        check_cancel(cancel)
    }

    pub(crate) fn check_stamps(&self, media: &ProjectMedia) -> Result<(), Issue> {
        for (path, expected) in &self.0 {
            let file = open(media, path, MAX_BYTES)?;
            if FileStamp::read(file.handle()).ok() != Some(expected.stamp) {
                return Err(changed());
            }
        }
        Ok(())
    }

    pub(super) fn copy(&self, media: &ProjectMedia, cancel: &CancelToken) -> Result<Copies, Issue> {
        let directory = tempfile::Builder::new()
            .prefix("opencompose-trial-")
            .tempdir()
            .map_err(|_| unverifiable("Cannot reserve private trial media storage."))?;
        let mut files = BTreeMap::new();
        self.read_again(media, cancel, |path, bytes, proof| {
            let file = directory.path().join(format!("{}.wav", files.len()));
            std::fs::write(&file, bytes)
                .map_err(|_| unverifiable("Cannot stage private trial media."))?;
            files.insert(path.to_owned(), (file, proof));
            Ok(())
        })?;
        Ok(Copies {
            _directory: directory,
            files,
        })
    }
}

impl Copies {
    pub(super) fn bind(&self, score: &mut Project) -> Result<(), Issue> {
        for clip in score.audio_clips_mut() {
            let (path, _) = self.files.get(&clip.file).ok_or_else(changed)?;
            clip.file = path
                .to_str()
                .ok_or_else(|| unverifiable("Trial media requires UTF-8 paths."))?
                .to_owned();
        }
        Ok(())
    }

    pub(super) fn check_observed(&self, dependencies: &TapDependencies) -> Result<(), Issue> {
        if dependencies.media.iter().any(|observed| {
            !self.files.values().any(|(_, proof)| {
                proof.sha256 == observed.sha256 && proof.stamp.length == observed.encoded_bytes
            })
        }) {
            Err(changed())
        } else {
            Ok(())
        }
    }
}
