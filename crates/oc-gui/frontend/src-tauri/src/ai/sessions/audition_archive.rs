//! The content-addressed audition archive beside the session store. A request
//! replays a bounded delivery clip; the operator keeps the full-window render.
//! Files outlive individual sessions so a fork retains valid references, and a
//! full archive evicts its oldest unreferenced file first.

use super::{CONTEXT_AUDITION, MESSAGES_FILE, Store, clip, message_protocol, native_audio};
use crate::private_fs;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

/// The stage file an MP3 encode writes before it is published.
pub(super) const AUDITION_RENDER_STAGE: &str = ".audition-render.part";

/// Content-addressed assets outlive individual sessions so forks retain valid
/// references. A full archive makes room by evicting its oldest files; a file a
/// live conversation names is evicted only after every unreferenced one.
pub(super) fn persist_auditions(
    root: &Path,
    messages: &mut [Value],
    settings: &crate::gui_settings::SessionAudioSettings,
) -> Result<Vec<EvictedAudition>, String> {
    persist_files(ArchiveSweep::new(root), messages, settings)
}

struct Handoff(PathBuf);

impl Drop for Handoff {
    fn drop(&mut self) {
        crate::commands::audition_scratch::finish_handoff(&self.0);
    }
}

/// Bind the native grant and optional listening archive to the producer's
/// live handoff. Explicit outputs have a separate immutable scratch copy.
pub(super) fn persist_live_audition(
    mut archive: ArchiveSweep<'_>,
    session_dir: &Path,
    message: &mut Value,
    result: &mut Value,
    settings: Option<&crate::gui_settings::SessionAudioSettings>,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let _handoff = result["source_render"]
        .as_str()
        .map(|path| Handoff(path.into()));
    let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    if cancelled() {
        return Err("Audition was cancelled before archiving".into());
    }
    let unavailable =
        native_audio::retain_audition(&mut archive, session_dir, message, result, cancel).is_err();
    result["native_reference_unavailable"] = json!(unavailable);
    if cancelled() {
        return Err("Audition was cancelled before archiving".into());
    }
    let Some(settings) = settings else {
        return Ok(());
    };
    if let Some(path) = result["source_render"].as_str()
        && message["input_audio"]["source_path"].as_str() == Some(path)
    {
        archive.handoff_sha = result["source_render_sha256"]
            .as_str()
            .filter(|hash| crate::project_data::is_sha256(hash))
            .map(str::to_owned);
    }
    persist_files(archive, std::slice::from_mut(message), settings).map(|_| ())
}

impl Store {
    pub(crate) fn archive_loop_audition(
        &self,
        session: &str,
        incarnation: Option<&str>,
        result: &mut Value,
        delivery: &mut Value,
        keep_listening: bool,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let _lock = self.mutation_lock()?;
        let (dir, _) = self.find(session)?;
        super::super::session_usage::verify_at(&dir, incarnation).map_err(|error| error.message)?;
        let settings = keep_listening.then(|| crate::gui_settings::load().session_audio);
        persist_live_audition(
            ArchiveSweep::new(&self.root),
            &dir,
            delivery,
            result,
            settings.as_ref(),
            Some(cancel),
        )
    }
}

fn persist_files(
    mut archive: ArchiveSweep<'_>,
    messages: &mut [Value],
    settings: &crate::gui_settings::SessionAudioSettings,
) -> Result<Vec<EvictedAudition>, String> {
    for message in messages {
        let Some(audio) = message.get("input_audio") else {
            continue;
        };
        let (_, raw) =
            super::super::media::decode_inline_audio(audio).map_err(|error| error.message)?;
        // The clip is the audio the model already listened to. Archive those
        // bytes and point the wire at them, so a later request replays the same
        // duration, channel count and rate. The render the clip was cut from can
        // be longer, wider and larger than one message may carry, so it stays
        // out of the delivery.
        let clip = archive.clip(&raw)?;
        let clip_path = Path::new(&clip.media.path);
        let descriptor = super::super::media::to_wire(clip.kind, &clip.media);
        // Keep the render by path. A later audition may request another
        // passage, but normal replay sends only the bounded delivery.
        let mut render_unavailable = audio["source_render_unavailable"]
            .as_bool()
            .unwrap_or(false);
        let render = audio
            .get("source_path")
            .filter(|_| !render_unavailable)
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .and_then(|source| {
                let result = archive.render(&source, settings);
                crate::commands::audition_scratch::finish_handoff(&source);
                match result {
                    Ok(path) if path != clip_path => Some(path),
                    Ok(_) => None,
                    Err(error) => {
                        log::warn!("audition render not archived: {error}");
                        render_unavailable = true;
                        None
                    }
                }
            });
        message_protocol::tag_new(message);
        let host_audition =
            message_protocol::kind(message).is_some_and(message_protocol::is_audition);
        let object = message.as_object_mut().ok_or("Invalid audition message")?;
        object.remove("input_audio");
        // The delivery is host context, not something the user typed: the
        // transcript and later compactions read this marker, not the label.
        if host_audition {
            object.insert("context".into(), json!(CONTEXT_AUDITION));
        }
        if let Some(render) = render {
            object.insert("source_render".into(), json!(render.to_string_lossy()));
        }
        if render_unavailable {
            object.insert("source_render_unavailable".into(), json!(true));
        }
        let media = object
            .entry("media")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid audition attachments")?;
        media.push(descriptor);
    }
    Ok(archive.evicted)
}

/// The audition archive's cap, shared by its two directories.
pub const AUDITION_ARCHIVE_BUDGET: u64 = 256 * 1024 * 1024;

/// One directory of the audition archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditionDir {
    pub dir: String,
    pub files: usize,
    pub bytes: u64,
}

/// What the audition archive holds. The budget covers both directories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditionArchive {
    pub media: AuditionDir,
    pub renders: AuditionDir,
    pub budget_bytes: u64,
}

/// A file the archive removed to stay inside its budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvictedAudition {
    /// The directory's name: `audition-media` or `audition-renders`.
    pub dir: String,
    pub file: String,
    pub bytes: u64,
}

/// Delivery clips: the bounded audio a request inlines, keyed by content.
pub(super) fn clip_dir(root: &Path) -> PathBuf {
    root.join("audition-media")
}

/// Full-rate renders kept for the operator. No request reads this directory.
pub(super) fn render_dir(root: &Path) -> PathBuf {
    root.join("audition-renders")
}

/// The archive as the Storage page reports it.
pub fn audition_archive(root: &Path) -> AuditionArchive {
    AuditionArchive {
        media: audition_dir(&clip_dir(root)),
        renders: audition_dir(&render_dir(root)),
        budget_bytes: AUDITION_ARCHIVE_BUDGET,
    }
}

fn audition_dir(dir: &Path) -> AuditionDir {
    let (files, bytes) = dir_usage(dir);
    AuditionDir {
        dir: dir.display().to_string(),
        files,
        bytes,
    }
}

fn dir_usage(dir: &Path) -> (usize, u64) {
    let mut files = 0;
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        files += 1;
        bytes = bytes.saturating_add(meta.len());
    }
    (files, bytes)
}

/// Every hash a saved conversation names, and each session's version folder.
pub(super) fn session_references(root: &Path) -> (std::collections::HashSet<String>, Vec<PathBuf>) {
    let (mut inventory, version_dirs) = session_inventory(root, true);
    inventory.referenced.extend(inventory.pinned);
    (inventory.referenced, version_dirs)
}

#[derive(Default)]
struct SessionInventory {
    referenced: HashSet<String>,
    pinned: HashSet<String>,
}

fn session_inventory(root: &Path, versions: bool) -> (SessionInventory, Vec<PathBuf>) {
    #[cfg(test)]
    tests::INVENTORIES.set(tests::INVENTORIES.get() + 1);
    let mut inventory = SessionInventory::default();
    inventory
        .pinned
        .extend(super::blind_listening::pinned_tokens(root, None));
    let mut version_dirs = Vec::new();
    for workspace in read_dirs(root) {
        for session in read_dirs(&workspace) {
            if versions {
                version_dirs.push(session.join("versions"));
            }
            inventory
                .pinned
                .extend(super::native_audio::active_pins(root, &session));
            conversation_tokens(&session.join(MESSAGES_FILE), &mut inventory.referenced);
        }
    }
    (inventory, version_dirs)
}

pub(super) fn pinned_bytes(paths: &HashSet<PathBuf>) -> u64 {
    paths.iter().fold(0u64, |bytes, path| {
        bytes
            .saturating_add(regular_len(path))
            .saturating_add(regular_len(&crate::render_clock::sidecar_path(path)))
    })
}

fn conversation_tokens(path: &Path, referenced: &mut HashSet<String>) {
    let Ok(input) = oc_audio::bounded_file::open_regular_no_follow(path) else {
        return;
    };
    let mut reader = input.take(super::MAX_SESSION_BYTES);
    let mut buffer = [0; 16 * 1024];
    let mut token = [0; 64];
    let mut len = 0usize;
    while let Ok(count) = reader.read(&mut buffer) {
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if byte.is_ascii_hexdigit() {
                if let Some(slot) = token.get_mut(len) {
                    *slot = byte.to_ascii_lowercase();
                }
                len = (len + 1).min(65);
            } else {
                if len == token.len()
                    && let Ok(value) = std::str::from_utf8(&token)
                {
                    referenced.insert(value.to_owned());
                }
                len = 0;
            }
        }
    }
    if len == token.len()
        && let Ok(value) = std::str::from_utf8(&token)
    {
        referenced.insert(value.to_owned());
    }
}

/// The directories under `root`, so the archive beside the sessions is never
/// read as a workspace.
pub(super) fn read_dirs(root: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "audition-media" || name == "audition-renders")
        })
}

// A synchronized WAV and its adjacent clock share one session reference.
fn archive_token(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let wav = name.strip_suffix(".wav.clock.json");
    wav.or_else(|| path.file_stem()?.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Delete every file in `dir` whose content hash no conversation names.
pub(super) fn sweep(dir: &Path, referenced: &std::collections::HashSet<String>, removed: &mut u64) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let stem = archive_token(&path);
        if referenced.contains(&stem) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            *removed += 1;
        }
    }
}

/// One write into the shared archive: the hashes conversations name, the files
/// this write already produced, and what it had to remove for room.
pub(super) struct ArchiveSweep<'a> {
    root: &'a Path,
    handoff_sha: Option<String>,
    inventory: Option<SessionInventory>,
    used: Option<u64>,
    protected: std::collections::HashSet<String>,
    evicted: Vec<EvictedAudition>,
}

impl<'a> ArchiveSweep<'a> {
    pub(super) fn new(root: &'a Path) -> Self {
        Self {
            root,
            handoff_sha: None,
            inventory: None,
            used: None,
            protected: std::collections::HashSet::new(),
            evicted: Vec::new(),
        }
    }

    fn used(&mut self) -> u64 {
        *self.used.get_or_insert_with(|| archived_bytes(self.root))
    }

    fn usage_requiring_eviction(&mut self, add: u64) -> Option<u64> {
        let used = self.used();
        (used.saturating_add(add) > AUDITION_ARCHIVE_BUDGET).then_some(used)
    }

    fn installed(&mut self, replaced: u64, bytes: u64) {
        self.used = Some(self.used().saturating_sub(replaced).saturating_add(bytes));
    }

    /// Makes room for `add` bytes, evicting the archive's oldest files.
    fn room(&mut self, add: u64) -> Result<(), String> {
        let Some(used) = self.usage_requiring_eviction(add) else {
            return Ok(());
        };
        if add > AUDITION_ARCHIVE_BUDGET {
            return Err(format!(
                "one audition file of {add} bytes is larger than the {} MiB archive",
                AUDITION_ARCHIVE_BUDGET / (1024 * 1024)
            ));
        }
        let inventory = self
            .inventory
            .get_or_insert_with(|| session_inventory(self.root, false).0);
        let evicted = make_room(self.root, used, add, inventory, &self.protected);
        let freed: u64 = evicted.iter().map(|entry| entry.bytes).sum();
        let used = used.saturating_sub(freed);
        self.used = Some(used);
        self.evicted.extend(evicted);
        if used.saturating_add(add) > AUDITION_ARCHIVE_BUDGET {
            return Err("The audition archive is full of files this turn is still writing".into());
        }
        Ok(())
    }

    /// Keep the bounded model delivery byte-for-byte so later turns hear
    /// the same sample rate, channels and duration.
    fn clip(&mut self, raw: &[u8]) -> Result<super::super::media::AttachedMedia, String> {
        use super::super::media::{AttachedMedia, MediaKind, MediaRef, attach};

        let hash = format!("{:x}", Sha256::digest(raw));
        let name = format!("{hash}.wav");
        let path = clip_dir(self.root).join(&name);
        self.protected.insert(hash.clone());
        if path.is_file() {
            if !path
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() == raw.len() as u64)
            {
                return Err("The saved listening copy has changed".into());
            }
            let clip = attach(&path.to_string_lossy())?;
            if clip.media.sha256 != hash {
                return Err("The saved listening copy has changed".into());
            }
            return Ok(clip);
        }
        self.room(raw.len() as u64)?;
        private_fs::write_atomic(&path, raw)
            .map_err(|error| format!("Could not save audition audio: {error}"))?;
        self.installed(0, raw.len() as u64);
        let duration_secs = hound::WavReader::new(std::io::Cursor::new(raw))
            .ok()
            .map(|wav| f64::from(wav.duration()) / f64::from(wav.spec().sample_rate));
        Ok(AttachedMedia {
            kind: MediaKind::Audio,
            media: MediaRef {
                name,
                path: path.to_string_lossy().into_owned(),
                mime: "audio/wav".into(),
                bytes: raw.len() as u64,
                duration_secs,
                sha256: hash,
                local_reference: false,
            },
        })
    }

    /// Archive the full window under the selected WAV or MP3 profile.
    pub(super) fn render(
        &mut self,
        source: &Path,
        settings: &crate::gui_settings::SessionAudioSettings,
    ) -> Result<PathBuf, String> {
        let scratch = crate::commands::audition_scratch::pin_reader(source)?;
        let expected = self.handoff_sha.take().filter(|_| {
            scratch.is_some()
                && matches!(
                    settings.format,
                    crate::gui_settings::SessionAudioFormat::Wav
                )
        });
        self.render_file(source, settings, expected.as_deref())
    }

    /// Keep the exact float bytes. Equal audio produced by different owners or
    /// revisions must not share a clock, even when both WAVs are silent.
    pub(super) fn retain_capture(
        &mut self,
        input: std::fs::File,
        clock: &crate::render_clock::ArtifactClock,
        cancel: Option<&AtomicBool>,
    ) -> Result<PathBuf, String> {
        let metadata = serde_json::to_vec(clock).map_err(|error| error.to_string())?;
        let token = format!("{:x}", Sha256::digest(&metadata));
        self.retain_native(
            input,
            &token,
            clock.encoded_bytes,
            &clock.output_sha256,
            Some(&metadata),
            cancel,
        )
    }

    /// Verify the immutable producer bytes before making the file visible or evicting other audio.
    pub(super) fn retain_native(
        &mut self,
        mut input: std::fs::File,
        token: &str,
        length: u64,
        expected: &str,
        clock: Option<&[u8]>,
        cancel: Option<&AtomicBool>,
    ) -> Result<PathBuf, String> {
        let size = length.saturating_add(clock.map_or(0, |bytes| bytes.len() as u64));
        if length == 0 || size > AUDITION_ARCHIVE_BUDGET {
            return Err("Native audio exceeds the audition archive budget".into());
        }
        let dir = render_dir(self.root);
        private_fs::ensure_dir(&dir).map_err(|error| error.to_string())?;
        let path = dir.join(format!("{token}.wav"));
        let sidecar = crate::render_clock::sidecar_path(&path);
        self.protected.insert(token.to_owned());
        let copy_matches = |input: &mut std::fs::File, output: &mut dyn std::io::Write| {
            read_render_bytes_cancellable(input, output, length, cancel)
                .is_ok_and(|hash| hash == expected)
        };
        if let Ok(mut archived) = oc_audio::bounded_file::open_regular_no_follow(&path)
            && copy_matches(&mut archived, &mut std::io::sink())
            && clock.is_none_or(|metadata| {
                oc_audio::bounded_file::BoundedRegularFile::try_open_no_follow(
                    &sidecar,
                    metadata.len(),
                )
                .and_then(|opened| {
                    opened
                        .read()
                        .map_err(oc_audio::bounded_file::ReadError::Invalid)
                })
                .is_ok_and(|stored| stored == metadata)
            })
        {
            return Ok(path);
        }
        let mut staged =
            tempfile::NamedTempFile::new_in(self.root).map_err(|error| error.to_string())?;
        if !copy_matches(&mut input, staged.as_file_mut()) {
            return Err("Native audio changed during retention or was cancelled".into());
        }
        let old_wav = regular_len(&path);
        let old_clock = regular_len(&sidecar);
        let new_clock = clock.map_or(old_clock, |bytes| bytes.len() as u64);
        let replaced = old_wav.saturating_add(old_clock);
        // The old sidecar is still present when the WAV is replaced.
        self.room(
            length
                .saturating_add(old_clock.max(new_clock))
                .saturating_sub(replaced),
        )?;
        staged
            .as_file()
            .sync_all()
            .map_err(|error| error.to_string())?;
        staged.persist(&path).map_err(|error| error.to_string())?;
        if let Some(metadata) = clock
            && let Err(error) = private_fs::write_atomic(&sidecar, metadata)
        {
            let _ = std::fs::remove_file(&path);
            return Err(error.to_string());
        }
        self.installed(replaced, length.saturating_add(new_clock));
        Ok(path)
    }

    pub(super) fn open_native(
        path: &Path,
        length: u64,
        digest: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<oc_audio::bounded_file::BoundedRegularFile, String> {
        let limit = AUDITION_ARCHIVE_BUDGET as usize;
        if length == 0 || length > AUDITION_ARCHIVE_BUDGET {
            return Err("Invalid native audio length".into());
        }
        let file = oc_audio::bounded_file::BoundedRegularFile::try_open_no_follow(path, limit)
            .map_err(|_| "Retained native audio expired")?;
        let mut input = file
            .handle()
            .try_clone()
            .map_err(|error| error.to_string())?;
        if file.metadata().len() != length
            || read_render_bytes_cancellable(&mut input, &mut std::io::sink(), length, cancel)
                .map_err(|error| error.to_string())?
                != digest
        {
            return Err("Retained native audio changed".into());
        }
        crate::render_clock::check_unchanged(&file)?;
        Ok(file)
    }

    /// Import a workspace-contained reference audio file into the session's
    /// `audition-renders` archive under the same content-addressed budget.
    /// `.wav` and `.mp3` files are copied verbatim; other supported formats
    /// (`.flac`, `.ogg`, `.aiff`, `.m4a`) are decoded to stereo float32 WAV.
    pub(super) fn attach_reference(
        &mut self,
        source: &Path,
        input: std::fs::File,
    ) -> Result<(PathBuf, crate::commands::AuditionSpan), String> {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .ok_or("Reference audio file must have an audio extension")?;
        if !matches!(
            ext.as_str(),
            "wav" | "mp3" | "flac" | "ogg" | "aiff" | "aif" | "m4a"
        ) {
            return Err(format!("Unsupported reference audio format '.{ext}'"));
        }
        use std::io::Read;
        let meta = input
            .metadata()
            .map_err(|error| format!("Could not read reference audio: {error}"))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("Reference audio path must be a non-empty regular file".into());
        }
        if meta.len() > AUDITION_ARCHIVE_BUDGET {
            return Err(format!(
                "Reference audio exceeds the {} MiB session archive budget",
                AUDITION_ARCHIVE_BUDGET / (1024 * 1024)
            ));
        }
        let media_dir = render_dir(self.root);
        private_fs::ensure_dir(&media_dir)
            .map_err(|error| format!("Could not prepare audition archive: {error}"))?;

        if matches!(ext.as_str(), "wav" | "mp3") {
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            input
                .take(meta.len() + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| format!("Could not read reference audio: {error}"))?;
            if bytes.len() as u64 != meta.len() {
                return Err("Reference audio changed while saving".into());
            }
            let hash = format!("{:x}", Sha256::digest(&bytes));
            let dest = media_dir.join(format!("{hash}.{ext}"));
            let validate = |path: &Path| {
                let file = std::fs::File::open(path)?;
                oc_engine::audio_clip::validate_audio_prefix(&dest, file)
                    .map_err(std::io::Error::other)
            };
            let info = if dest.is_file() {
                validate(&dest)
                    .map_err(|error| format!("Could not decode reference audio: {error}"))?
            } else {
                // Keep the temporary outside the archive usage scan. Validate
                // the exact staged bytes before evicting or publishing.
                let stage = self.root.join(".reference-audio.part");
                let mut info = None;
                oc_audio::private_fs::write_atomic_with_publish(&stage, &bytes, |staged, _| {
                    info = Some(validate(staged)?);
                    self.room(bytes.len() as u64)
                        .map_err(std::io::Error::other)?;
                    std::fs::rename(staged, &dest)?;
                    self.installed(0, bytes.len() as u64);
                    Ok(())
                })
                .map_err(|error| format!("Could not save reference audio: {error}"))?;
                info.ok_or("Missing validated reference audio")?
            };
            self.protected.insert(hash);
            return Ok((
                dest,
                crate::commands::AuditionSpan::new(
                    info.sample_rate,
                    info.channels,
                    info.frames,
                    0.0,
                ),
            ));
        }

        // Decode non-WAV/MP3 reference into stereo WAV so saved_audition_render_path
        // and every analysis tool can read it without external codecs.
        // A private copy feeds the path-based decoder without reopening
        // the workspace file after admission.
        let mut staged_input = tempfile::Builder::new()
            .prefix(".reference-input-")
            .suffix(&format!(".{ext}"))
            .tempfile_in(self.root)
            .map_err(|error| format!("Could not stage reference audio: {error}"))?;
        let copied = std::io::copy(&mut input.take(meta.len() + 1), staged_input.as_file_mut())
            .map_err(|error| format!("Could not stage reference audio: {error}"))?;
        if copied != meta.len() {
            return Err("Reference audio changed while saving".into());
        }
        let decoded = oc_engine::media_cache::shared()
            .decoded(staged_input.path())
            .map_err(|error| format!("Could not decode reference audio: {error}"))?;
        let frames = decoded.frames();
        let estimated = (frames as u64).saturating_mul(8).saturating_add(4096);
        if estimated > AUDITION_ARCHIVE_BUDGET {
            return Err(format!(
                "Decoded reference audio exceeds the {} MiB session archive budget",
                AUDITION_ARCHIVE_BUDGET / (1024 * 1024)
            ));
        }
        let samples = decoded.read_window(0..frames)?;
        let stage = self.root.join(format!(".ref-{}.part", std::process::id()));
        oc_engine::wav::write_stereo_f32_wav(&stage, &samples, decoded.sample_rate())?;
        let bytes = std::fs::read(&stage)
            .map_err(|error| format!("Could not read staged reference WAV: {error}"))?;
        let _ = std::fs::remove_file(&stage);
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let dest = media_dir.join(format!("{hash}.wav"));
        self.protected.insert(hash);
        if !dest.is_file() {
            self.room(bytes.len() as u64)?;
            private_fs::write_atomic(&dest, &bytes)
                .map_err(|error| format!("Could not save reference audio: {error}"))?;
            self.installed(0, bytes.len() as u64);
        }
        Ok((
            dest,
            crate::commands::AuditionSpan::new(decoded.sample_rate(), 2, Some(frames as u64), 0.0),
        ))
    }

    fn render_file(
        &mut self,
        source: &Path,
        settings: &crate::gui_settings::SessionAudioSettings,
        expected: Option<&str>,
    ) -> Result<PathBuf, String> {
        let media_dir = render_dir(self.root);
        let mut input = std::fs::File::open(source)
            .map_err(|error| format!("Could not open the render: {error}"))?;
        let length = input
            .metadata()
            .map_err(|error| format!("Could not measure the render: {error}"))?
            .len();
        if length > AUDITION_ARCHIVE_BUDGET {
            return Err("The full render exceeds the audition archive budget".into());
        }
        let write_verified = |input: &mut std::fs::File, path: &Path, hash: &str| {
            private_fs::write_atomic_with(path, |file| {
                if read_render_bytes(input, file, length)? != hash {
                    return Err(std::io::Error::other("The render changed while saving"));
                }
                Ok(())
            })
            .map_err(|error| format!("Could not save audition render: {error}"))
        };
        // Use another handle to the pinned file, including when the path is
        // replaced while the archive is being written.
        let open_wav = |input: &std::fs::File| oc_engine::wav::open_file_reader(input.try_clone()?);
        let key_for = |hash: &str, profile: &str| {
            format!("{:x}", Sha256::digest(format!("{hash}:{profile}")))
        };
        let wav_path = |hash: &str| {
            let key = key_for(hash, "wav-44100");
            let path = media_dir.join(format!("{key}.wav"));
            (key, path)
        };

        // A pinned stage has a producer digest. Verify it inside the private
        // write if no eviction is needed, otherwise verify before eviction.
        if matches!(
            settings.format,
            crate::gui_settings::SessionAudioFormat::Wav
        ) && let Some(expected) = expected
        {
            let (key, path) = wav_path(expected);
            if !path.is_file()
                && let Ok(wav) = open_wav(&input)
            {
                if wav.spec().sample_rate == 44_100 {
                    if self.usage_requiring_eviction(length).is_none() {
                        drop(wav);
                        write_verified(&mut input, &path, expected)?;
                        self.installed(0, length);
                        self.protected.insert(key);
                        return Ok(path);
                    }
                } else if let Some(mut conversion) =
                    oc_engine::wav::PcmWavConversion::new(wav, 44_100)
                    && self
                        .usage_requiring_eviction(conversion.encoded_len())
                        .is_none()
                {
                    match write_converted_wav(&mut input, &path, &mut conversion, length, expected)
                    {
                        Ok(()) => {
                            self.installed(0, conversion.encoded_len());
                            self.protected.insert(key);
                            return Ok(path);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {}
                        Err(error) => {
                            return Err(format!("Could not save audition audio: {error}"));
                        }
                    }
                }
            }
        }
        let hash = read_render_bytes(&mut input, &mut std::io::sink(), length)
            .map_err(|error| format!("Could not read the render: {error}"))?;
        if expected.is_some_and(|expected| expected != hash) {
            return Err("The render changed while saving".into());
        }
        let write_original =
            |input: &mut std::fs::File, path: &Path| write_verified(input, path, &hash);
        let archive_key = |profile: &str| key_for(&hash, profile);
        let verify_source = || {
            let source_hash = std::fs::File::open(source)
                .and_then(|mut file| read_render_bytes(&mut file, &mut std::io::sink(), length))
                .map_err(|error| format!("Could not verify the render: {error}"))?;
            if source_hash != hash {
                return Err("The render changed while saving".into());
            }
            Ok::<(), String>(())
        };
        match settings.format {
            crate::gui_settings::SessionAudioFormat::Wav => {
                let (key, path) = wav_path(&hash);
                self.protected.insert(key);
                if !path.is_file() {
                    // The archive is a standard 44.1 kHz stereo file a DAW can
                    // open, independent of the rate the model's clip is shaped to.
                    if let Ok(wav) = open_wav(&input) {
                        let spec = wav.spec();
                        if spec.sample_rate == 44_100 {
                            drop(wav);
                            self.room(length)?;
                            write_original(&mut input, &path)?;
                            self.installed(0, length);
                            return Ok(path);
                        }
                        if let Some(mut conversion) =
                            oc_engine::wav::PcmWavConversion::new(wav, 44_100)
                        {
                            self.room(conversion.encoded_len())?;
                            let saved = write_converted_wav(
                                &mut input,
                                &path,
                                &mut conversion,
                                length,
                                &hash,
                            );
                            match saved {
                                Ok(()) => {
                                    self.installed(0, conversion.encoded_len());
                                    return Ok(path);
                                }
                                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {}
                                Err(error) => {
                                    return Err(format!("Could not save audition audio: {error}"));
                                }
                            }
                        }
                    }
                    let decoded = oc_engine::audio_clip::decode(source)
                        .ok()
                        .filter(|audio| audio.sample_rate != 44_100);
                    if let Some(decoded) = decoded {
                        let resampled = oc_engine::resample::resample(
                            &decoded.samples,
                            decoded.sample_rate,
                            44_100,
                            oc_engine::resample::ResampleQuality::DEFAULT_RENDER,
                        )?;
                        let wav = oc_engine::wav::pcm_wav_bytes(&resampled, 44_100, 2)?;
                        verify_source()?;
                        self.room(wav.len() as u64)?;
                        private_fs::write_atomic(&path, &wav)
                            .map_err(|error| format!("Could not save audition audio: {error}"))?;
                        self.installed(0, wav.len() as u64);
                    } else {
                        self.room(length)?;
                        write_original(&mut input, &path)?;
                        self.installed(0, length);
                    }
                }
                Ok(path)
            }
            crate::gui_settings::SessionAudioFormat::Mp3 => {
                let wav = open_wav(&input).ok();
                let profile = match &wav {
                    Some(wav) => {
                        let rate = archive_mp3_rate(wav.spec().sample_rate);
                        let bitrate = mp3_bitrate(rate, settings.mp3_kbps);
                        format!("mp3-cbr-{rate}-{bitrate}")
                    }
                    None => format!("mp3-cbr-requested-{}", settings.mp3_kbps),
                };
                let key = archive_key(&profile);
                let path = media_dir.join(format!("{key}.mp3"));
                self.protected.insert(key);
                if path.is_file() {
                    return Ok(path);
                }
                let mp3_spec = |rate| oc_engine::encode::EncodeSpec {
                    container: oc_dsl::ast::ExportContainer::Mp3,
                    wav: oc_engine::encode::WavOptions::default(),
                    flac: oc_engine::encode::FlacOptions::default(),
                    mp3: oc_engine::encode::Mp3Options {
                        bitrate: mp3_bitrate(rate, settings.mp3_kbps),
                        vbr_quality: None,
                    },
                    sample_rate: rate,
                    channels: 2,
                };
                private_fs::ensure_dir(&media_dir).map_err(|error| {
                    format!("Could not create the audition render archive: {error}")
                })?;
                // Keep incomplete encodes out of the archive and account for
                // the encoded size before making the final name visible.
                let stage = self.root.join(AUDITION_RENDER_STAGE);
                private_fs::write_atomic(&stage, &[])
                    .map_err(|error| format!("Could not stage the audition render: {error}"))?;
                let encoded = (|| {
                    if let Some(wav) = wav {
                        let rate = wav.spec().sample_rate;
                        if archive_mp3_rate(rate) == rate {
                            return oc_engine::encode::mp3::transcode_at_source_rate(
                                source,
                                &stage,
                                &mp3_spec(rate),
                            );
                        }
                        if let Some(mut conversion) =
                            oc_engine::wav::PcmWavConversion::new(wav, 48_000)
                        {
                            return oc_engine::encode::mp3::transcode_resampled_wav(
                                source,
                                &mut conversion,
                                &stage,
                                &mp3_spec(48_000),
                            );
                        }
                    }
                    let audio = oc_engine::audio_clip::decode(source)?;
                    if archive_mp3_rate(audio.sample_rate) == audio.sample_rate {
                        return oc_engine::encode::encode_to_file(
                            &stage,
                            &mp3_spec(audio.sample_rate),
                            &audio.samples,
                        )
                        .map(|_| ());
                    }
                    let resampled = oc_engine::resample::resample(
                        &audio.samples,
                        audio.sample_rate,
                        48_000,
                        oc_engine::resample::ResampleQuality::DEFAULT_RENDER,
                    )?;
                    oc_engine::encode::encode_to_file(&stage, &mp3_spec(48_000), &resampled)
                        .map(|_| ())
                })();
                if let Err(error) = encoded {
                    log::warn!("Could not encode the audition render as MP3: {error}");
                    let _ = std::fs::remove_file(&stage);
                    let key = archive_key("original-fallback");
                    let wav = media_dir.join(format!("{key}.wav"));
                    self.protected.insert(key);
                    if !wav.is_file() {
                        self.room(length)?;
                        write_original(&mut input, &wav)?;
                        self.installed(0, length);
                    }
                    return Ok(wav);
                }
                let published: Result<(), String> = (|| {
                    verify_source()?;
                    let length = std::fs::metadata(&stage)
                        .map_err(|error| format!("Could not measure the archived MP3: {error}"))?
                        .len();
                    self.room(length)?;
                    std::fs::rename(&stage, &path)
                        .map_err(|error| format!("Could not publish the archived MP3: {error}"))?;
                    self.installed(0, length);
                    Ok(())
                })();
                if published.is_err() {
                    let _ = std::fs::remove_file(&stage);
                }
                published?;
                Ok(path)
            }
        }
    }
}

fn write_converted_wav<R: std::io::Read + std::io::Seek>(
    input: &mut std::fs::File,
    path: &Path,
    conversion: &mut oc_engine::wav::PcmWavConversion<R>,
    length: u64,
    expected: &str,
) -> std::io::Result<()> {
    private_fs::write_atomic_with(path, |file| {
        conversion.write(file)?;
        if read_render_bytes(input, &mut std::io::sink(), length)? != expected {
            return Err(std::io::Error::other("The render changed while saving"));
        }
        Ok(())
    })
}

/// Hash or copy the same bounded source without materializing the full render.
fn read_render_bytes(
    input: &mut std::fs::File,
    output: &mut impl std::io::Write,
    length: u64,
) -> std::io::Result<String> {
    read_render_bytes_cancellable(input, output, length, None)
}

fn read_render_bytes_cancellable(
    input: &mut std::fs::File,
    output: &mut (impl std::io::Write + ?Sized),
    length: u64,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<String> {
    use std::io::{Read, Seek};
    #[cfg(test)]
    tests::READS.set(tests::READS.get() + 1);
    input.rewind()?;
    let mut hash = Sha256::new();
    let mut remaining = length;
    let mut buffer = [0; 64 * 1024];
    while remaining > 0 {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
            return Err(std::io::Error::other("Native audio read was cancelled"));
        }
        let count = remaining.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
        remaining -= count as u64;
    }
    if input.read(&mut buffer[..1])? != 0 {
        return Err(std::io::Error::other("The render grew while saving"));
    }
    input.rewind()?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn archived_bytes(root: &Path) -> u64 {
    dir_usage(&clip_dir(root))
        .1
        .saturating_add(dir_usage(&render_dir(root)).1)
}

pub(super) fn regular_len(path: &Path) -> u64 {
    path.symlink_metadata()
        .ok()
        .filter(|metadata| metadata.is_file())
        .map_or(0, |metadata| metadata.len())
}

/// Removes the oldest files the archive may give up until `add` more bytes fit.
///
/// Unreferenced files go first, oldest first. A referenced render goes before a
/// referenced clip, because a clip is what a later request replays; a render is
/// the operator's copy, and a message that names one keeps the path after the
/// file is gone. Never removes a file this write produced.
fn make_room(
    root: &Path,
    mut used: u64,
    add: u64,
    inventory: &SessionInventory,
    protected: &std::collections::HashSet<String>,
) -> Vec<EvictedAudition> {
    if used.saturating_add(add) <= AUDITION_ARCHIVE_BUDGET {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let mut available = 0u64;
    for (dir, is_clip) in [(clip_dir(root), true), (render_dir(root), false)] {
        let label = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            // Evict clock metadata with its WAV. Orphaned metadata can
            // still be collected after an interrupted publication.
            if let Some(wav) = path
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|name| name.strip_suffix(".clock.json"))
                && dir.join(wav).is_file()
            {
                continue;
            }
            let stem = archive_token(&path);
            if protected.contains(&stem) || inventory.pinned.contains(&stem) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let referenced = inventory.referenced.contains(&stem);
            let bytes = meta.len();
            available = available.saturating_add(bytes);
            if path.extension().is_some_and(|extension| extension == "wav") {
                available = available
                    .saturating_add(regular_len(&crate::render_clock::sidecar_path(&path)));
            }
            candidates.push((
                referenced,
                is_clip && referenced,
                meta.modified().unwrap_or(UNIX_EPOCH),
                label.clone(),
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string(),
                bytes,
            ));
        }
    }
    if used.saturating_add(add).saturating_sub(available) > AUDITION_ARCHIVE_BUDGET {
        return Vec::new();
    }
    candidates.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
            .then(left.3.cmp(&right.3))
            .then(left.4.cmp(&right.4))
    });
    let mut evicted = Vec::new();
    for (_, _, _, dir, file, bytes) in candidates {
        if used.saturating_add(add) <= AUDITION_ARCHIVE_BUDGET {
            break;
        }
        if std::fs::remove_file(root.join(&dir).join(&file)).is_ok() {
            used = used.saturating_sub(bytes);
            if file.ends_with(".wav") {
                let sidecar = crate::render_clock::sidecar_path(&root.join(&dir).join(&file));
                if let Ok(meta) = sidecar.symlink_metadata()
                    && meta.is_file()
                    && std::fs::remove_file(&sidecar).is_ok()
                {
                    used = used.saturating_sub(meta.len());
                    evicted.push(EvictedAudition {
                        dir: dir.clone(),
                        file: format!("{file}.clock.json"),
                        bytes: meta.len(),
                    });
                }
            }
            evicted.push(EvictedAudition { dir, file, bytes });
        }
    }
    evicted
}

/// Keep a supported source rate, or use the archive's resampling rate.
pub(super) fn archive_mp3_rate(source_rate: u32) -> u32 {
    if oc_engine::encode::mp3::Mp3Version::for_sample_rate(source_rate).is_some() {
        source_rate
    } else {
        48_000
    }
}

/// Round a stored preference down to a CBR value the encoder accepts.
pub(super) fn mp3_bitrate(rate: u32, wanted: u32) -> u32 {
    let table = oc_engine::encode::mp3::Mp3Version::for_sample_rate(rate)
        .expect("archive MP3 rate is supported")
        .bitrates();
    table
        .iter()
        .rev()
        .copied()
        .find(|&bitrate| bitrate <= wanted)
        .unwrap_or(table[0])
}

/// Bound replay only, never the stored conversation. The newest explicit user
/// attachments win; older saved clips stay on disk and are named as omitted.
pub fn bound_media_replay(outbound: &mut [Value], incoming: &[Value]) {
    let newest = incoming
        .iter()
        .rev()
        .find(|message| message["role"] == "user");
    let mut required = std::collections::HashSet::new();
    if let Some(message) = incoming.iter().rev().find(|message| {
        message["role"] == "user"
            && message["media"]
                .as_array()
                .is_some_and(|media| !media.is_empty())
    }) && let Some(media) = message["media"].as_array()
    {
        for item in media {
            required.insert(item["sha256"].as_str().unwrap_or_default().to_owned());
        }
    }
    if let Some(message) = newest
        && let Some(data) = message["input_audio"]["data"].as_str()
    {
        use base64::Engine as _;
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
            required.insert(format!("{:x}", Sha256::digest(bytes)));
        }
    }
    let cost = |entry: &Value| {
        if entry["local_reference"].as_bool() == Some(true) {
            return 0;
        }
        entry["bytes"].as_u64().unwrap_or(0).saturating_add(2) / 3 * 4
    };
    let mut used = outbound
        .iter()
        .filter_map(|m| m["media"].as_array())
        .flatten()
        .filter(|entry| required.contains(entry["sha256"].as_str().unwrap_or_default()))
        .map(cost)
        .sum::<u64>();
    let mut omitted = Vec::new();
    let mut omitted_count = 0;
    for message in outbound.iter_mut().rev() {
        let Some(media) = message.get_mut("media").and_then(Value::as_array_mut) else {
            continue;
        };
        media.retain(|entry| {
            if entry["local_reference"].as_bool() == Some(true)
                || required.contains(entry["sha256"].as_str().unwrap_or_default())
            {
                return true;
            }
            let size = cost(entry);
            if used.saturating_add(size) <= super::super::media::MAX_REQUEST_INLINE_BYTES as u64 {
                used += size;
                true
            } else {
                omitted_count += 1;
                if omitted.len() < 8 {
                    omitted.push(format!(
                        "{} at {}",
                        clip(entry["name"].as_str().unwrap_or("audio"), 100),
                        clip(entry["path"].as_str().unwrap_or(""), 300)
                    ));
                }
                false
            }
        });
    }
    if omitted_count > 0
        && let Some(message) = outbound
            .iter_mut()
            .rev()
            .find(|message| message["role"] == "user")
    {
        let content = message["content"].as_str().unwrap_or_default();
        message["content"] = json!(format!(
            "{content}\n[Audio replay budget: {omitted_count} older attachment(s) are saved on disk but NOT included in this request. Do not claim to have heard them. Request reattachment of a listed file when needed. Up to 8 omitted files: {}]",
            omitted.join("; ")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static INVENTORIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn repeated_archive_evictions_reuse_one_session_inventory() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let dir = render_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let half = AUDITION_ARCHIVE_BUDGET / 2;
        let write_sparse = |name: &str| {
            std::fs::File::create(dir.join(format!("{name}.wav")))
                .unwrap()
                .set_len(half)
                .unwrap();
        };
        write_sparse("old-first");
        write_sparse("old-second");
        INVENTORIES.set(0);
        let mut sweep = ArchiveSweep::new(root);
        for name in ["new-first", "new-second"] {
            sweep.room(half).unwrap();
            write_sparse(name);
            sweep.installed(0, half);
            sweep.protected.insert(name.to_owned());
            assert_eq!(archived_bytes(root), AUDITION_ARCHIVE_BUDGET);
        }
        assert!(sweep.room(1).is_err());
        assert_eq!(sweep.evicted.len(), 2);
        assert_eq!(INVENTORIES.get(), 1);
        assert_eq!(archived_bytes(root), AUDITION_ARCHIVE_BUDGET);
        assert!(dir.join("new-first.wav").is_file());
        assert!(dir.join("new-second.wav").is_file());
    }

    #[test]
    fn terminal_converted_wav_verifies_source_once_without_evicting() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let source = root.join("source.wav");
        let bytes = oc_engine::wav::pcm_wav_bytes(&[0.25; 24_000], 48_000, 2).unwrap();
        let digest = crate::project_data::content_sha256_bytes(&bytes).unwrap();
        let render = || {
            READS.set(0);
            ArchiveSweep::new(root).render_file(&source, &Default::default(), Some(&digest))
        };
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(&source, &changed).unwrap();
        assert!(render().is_err());
        assert_eq!(READS.get(), 1);
        assert_eq!(std::fs::read_dir(render_dir(root)).unwrap().count(), 0);

        std::fs::write(&source, &bytes).unwrap();
        let path = render().unwrap();
        assert_eq!(READS.get(), 1);
        let wav = hound::WavReader::open(&path).unwrap();
        assert_eq!(wav.spec().sample_rate, 44_100);
        assert_eq!(wav.duration(), 11_025);
        assert_eq!(render().unwrap(), path);
        assert_eq!(READS.get(), 1);
    }

    #[test]
    fn terminal_digest_does_not_change_the_requested_mp3_profile() {
        use crate::gui_settings::{SessionAudioFormat, SessionAudioSettings};

        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.wav");
        let bytes = oc_engine::wav::pcm_wav_bytes(&[0.25; 24_000], 48_000, 2).unwrap();
        let digest = crate::project_data::content_sha256_bytes(&bytes).unwrap();
        std::fs::write(&source, bytes).unwrap();

        let retained = ArchiveSweep::new(root.path())
            .render_file(
                &source,
                &SessionAudioSettings {
                    format: SessionAudioFormat::Mp3,
                    ..Default::default()
                },
                Some(&digest),
            )
            .unwrap();
        assert_eq!(retained.extension().unwrap(), "mp3");
    }

    #[test]
    fn terminal_original_verifies_while_copying_and_rechecks_hits() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let source = root.join("source.wav");
        let bytes = oc_engine::wav::pcm_wav_bytes(&[0.25; 1024], 44_100, 2).unwrap();
        let digest = crate::project_data::content_sha256_bytes(&bytes).unwrap();
        std::fs::create_dir_all(render_dir(root)).unwrap();
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        let render = || {
            READS.set(0);
            ArchiveSweep::new(root).render_file(&source, &Default::default(), Some(&digest))
        };

        // A failed temporary must neither publish a file nor displace other takes.
        std::fs::write(&source, &changed).unwrap();
        assert!(render().is_err());
        assert_eq!(std::fs::read_dir(render_dir(root)).unwrap().count(), 0);
        let old = render_dir(root).join("old.wav");
        std::fs::File::create(&old)
            .unwrap()
            .set_len(AUDITION_ARCHIVE_BUDGET)
            .unwrap();
        assert!(render().is_err());
        assert!(old.exists());
        std::fs::remove_file(old).unwrap();

        std::fs::write(&source, &bytes).unwrap();
        let path = render().unwrap();
        assert_eq!(READS.get(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(render().unwrap(), path);
        assert_eq!(READS.get(), 1);
        std::fs::write(&source, &changed).unwrap();
        assert!(render().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // A source outside the pinned pool cannot borrow the staged digest.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&source, &bytes).unwrap();
        let mut archive = ArchiveSweep::new(root);
        archive.handoff_sha = Some(digest.clone());
        READS.set(0);
        assert_eq!(archive.render(&source, &Default::default()).unwrap(), path);
        assert_eq!(READS.get(), 2);
    }
}
