//! Session-local grants for native captures kept in the audition archive.

use super::{
    Store,
    audition_archive::{self, ArchiveSweep},
};
use crate::{
    private_fs, project_ownership::open_directory_handle, render_clock::ArtifactClock,
    tool_registry::ToolId,
};
use oc_audio::bounded_file::{BoundedRegularFile, FileStamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{Read, Seek},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const PREFIX: &str = "native:";
const DIRECTORY: &str = "native-references";
const MAX_GRANTS: usize = 256;
const MAX_GRANT_BYTES: usize = 1024 * 1024;
const MAX_PLAN_VERIFY_BYTES: u64 = 1024 * 1024;
const MAX_PAGE_SAMPLES: usize = 65_536;
const MAX_PIN_BYTES: usize = 1024;
const PIN_FILE: &str = "pins.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanAudioCheck {
    Verified,
    Deferred,
    Unavailable,
    Unauthorized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeEncoding {
    Float32,
    Pcm8,
    Pcm16,
    Pcm24,
    Pcm32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct NativeAudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub encoding: NativeEncoding,
}

impl NativeAudioFormat {
    fn from_reader(wav: &hound::WavReader<impl Read>) -> Result<Self, String> {
        use hound::SampleFormat::{Float, Int};
        let spec = wav.spec();
        let encoding = match (spec.sample_format, spec.bits_per_sample) {
            (Float, 32) => NativeEncoding::Float32,
            (Int, 8) => NativeEncoding::Pcm8,
            (Int, 16) => NativeEncoding::Pcm16,
            (Int, 24) => NativeEncoding::Pcm24,
            (Int, 32) => NativeEncoding::Pcm32,
            _ => return Err("Unsupported native WAV encoding".into()),
        };
        let frames = u64::from(wav.duration());
        if frames == 0 || spec.channels == 0 || spec.sample_rate == 0 {
            return Err("Invalid native WAV geometry".into());
        }
        Ok(Self {
            sample_rate: spec.sample_rate,
            channels: spec.channels,
            frames,
            encoding,
        })
    }

    fn read(input: &File) -> Result<Self, String> {
        let mut input = input.try_clone().map_err(|_| "Cannot read native WAV")?;
        input.rewind().map_err(|_| "Cannot read native WAV")?;
        let wav = oc_engine::wav::open_file_reader(input).map_err(|_| "Invalid native WAV")?;
        Self::from_reader(&wav)
    }
}

/// Interleaved samples are kept in the worker's address space.
#[derive(Debug)]
pub(crate) enum NativeSamples {
    Float(Vec<f32>),
    Pcm(Vec<i32>),
}

#[derive(Debug)]
pub(crate) struct NativeAudioPage {
    pub format: NativeAudioFormat,
    pub clock: Value,
    pub start_frame: u64,
    pub end_frame_exclusive: u64,
    pub next_frame: Option<u64>,
    pub samples: NativeSamples,
}

impl NativeAudioPage {
    pub(crate) fn into_artifact(self) -> Result<Value, String> {
        use base64::Engine as _;
        let (sample_format, bits_per_sample) = match self.format.encoding {
            NativeEncoding::Float32 => (hound::SampleFormat::Float, 32),
            NativeEncoding::Pcm8 => (hound::SampleFormat::Int, 8),
            NativeEncoding::Pcm16 => (hound::SampleFormat::Int, 16),
            NativeEncoding::Pcm24 => (hound::SampleFormat::Int, 24),
            NativeEncoding::Pcm32 => (hound::SampleFormat::Int, 32),
        };
        let spec = hound::WavSpec {
            channels: self.format.channels,
            sample_rate: self.format.sample_rate,
            bits_per_sample,
            sample_format,
        };
        let mut bytes = Vec::new();
        let mut writer = hound::WavWriter::new(std::io::Cursor::new(&mut bytes), spec)
            .map_err(|_| "Cannot encode the native audio page")?;
        match self.samples {
            NativeSamples::Float(samples) => {
                for sample in samples {
                    writer
                        .write_sample(sample)
                        .map_err(|_| "Cannot encode the native audio page")?;
                }
            }
            NativeSamples::Pcm(samples) => {
                for sample in samples {
                    writer
                        .write_sample(sample)
                        .map_err(|_| "Cannot encode the native audio page")?;
                }
            }
        }
        writer
            .finalize()
            .map_err(|_| "Cannot encode the native audio page")?;
        Ok(
            json!({"ok":true, "audio":{"mime":"audio/wav", "base64":base64::engine::general_purpose::STANDARD.encode(bytes),
            "sample_rate":self.format.sample_rate,"channels":self.format.channels},"native_format":self.format,
            "clock":self.clock,"start_frame":self.start_frame,"end_frame_exclusive":self.end_frame_exclusive,
            "next_frame":self.next_frame}),
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct AuditionClock {
    // Equal PCM can come from different signal paths. Bind the checked
    // address to the grant, including when the caller reads a later page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signal_selector: Option<String>,
    project_id: Option<String>,
    revision: u64,
    content_epoch: u64,
    dsl_sha: String,
    provisional: bool,
    start_s: f64,
    end_s: f64,
    audition_start_s: Option<f64>,
    partial_render: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Provenance {
    Capture {
        artifact: Box<ArtifactClock>,
    },
    Audition {
        clock: AuditionClock,
        output_sha256: String,
        encoded_bytes: u64,
    },
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Grant {
    format: NativeAudioFormat,
    provenance: Provenance,
}

impl Grant {
    fn tool(&self) -> ToolId {
        match &self.provenance {
            Provenance::Capture { .. } => ToolId::RenderRange,
            Provenance::Audition { .. } => ToolId::AuditionRange,
        }
    }

    pub(super) fn capture(input: &File, artifact: ArtifactClock) -> Result<Self, String> {
        let context = &artifact.context;
        if context.partial_render
            || artifact.source.validity == crate::render_clock::RenderValidity::Partial
        {
            return Err("Partial captures cannot grant native audio evidence".into());
        }
        let format = NativeAudioFormat::read(input)?;
        if format.encoding != NativeEncoding::Float32
            || format.sample_rate != context.sample_rate
            || format.channels != context.channels
            || Some(format.frames)
                != context
                    .realized
                    .end_frame_exclusive
                    .checked_sub(context.realized.start_frame)
        {
            return Err("Native WAV does not match its capture clock".into());
        }
        Ok(Self {
            format,
            provenance: Provenance::Capture {
                artifact: Box::new(artifact),
            },
        })
    }

    fn audition(input: &File, result: &Value) -> Result<Self, String> {
        let evidence = &result["clip_evidence"];
        let missing = || "Audition has no verified native provenance";
        let output_sha256 = result["source_render_sha256"]
            .as_str()
            .filter(|hash| crate::project_data::is_sha256(hash))
            .ok_or_else(missing)?;
        let dsl_sha = evidence["dsl_sha"]
            .as_str()
            .filter(|hash| crate::project_data::is_sha256(hash))
            .ok_or_else(missing)?;
        let format = NativeAudioFormat::read(input)?;
        let reported = &result["full_render_format"];
        if reported["sample_rate"].as_u64() != Some(format.sample_rate.into())
            || reported["channels"].as_u64() != Some(format.channels.into())
            || reported["frames"].as_u64() != Some(format.frames)
        {
            return Err("Native WAV does not match the audition window".into());
        }
        let clock = AuditionClock {
            signal_selector: evidence["signal_selector"].as_str().map(str::to_owned),
            project_id: evidence["project_id"]
                .as_str()
                .filter(|id| crate::project_data::is_sha256(id))
                .map(str::to_owned),
            revision: evidence["revision"].as_u64().ok_or_else(missing)?,
            content_epoch: evidence["content_epoch"].as_u64().ok_or_else(missing)?,
            dsl_sha: dsl_sha.to_owned(),
            provisional: evidence["provisional"].as_bool().ok_or_else(missing)?,
            start_s: reported["start_s"].as_f64().ok_or_else(missing)?,
            end_s: reported["end_s"].as_f64().ok_or_else(missing)?,
            audition_start_s: result["audition_start_s"].as_f64(),
            partial_render: result["partial_render"].as_bool() == Some(true),
        };
        let encoded_bytes = input
            .metadata()
            .map_err(|_| "Cannot inspect native WAV")?
            .len();
        Ok(Self {
            format,
            provenance: Provenance::Audition {
                clock,
                output_sha256: output_sha256.to_owned(),
                encoded_bytes,
            },
        })
    }

    fn token(&self) -> Result<String, String> {
        let bytes = match &self.provenance {
            Provenance::Capture { artifact } => serde_json::to_vec(artifact),
            Provenance::Audition { .. } => serde_json::to_vec(self),
        }
        .map_err(|_| "Cannot encode native provenance")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    fn clock(&self, token: &str) -> Value {
        match &self.provenance {
            Provenance::Capture { artifact } => json!(artifact.context.receipt()),
            Provenance::Audition { clock, .. } => {
                let mut value = json!(clock);
                value["capture_id"] = json!(token);
                value["quality"] = json!(if clock.audition_start_s.is_some() {
                    "finite_history"
                } else {
                    "audition"
                });
                value
            }
        }
    }

    pub(super) fn receipt(&self, result: &mut Value) -> Result<(), String> {
        let token = self.token()?;
        result["native_reference"] = json!(format!("{PREFIX}{token}"));
        result["native_format"] = json!(self.format);
        result["clock"] = self.clock(&token);
        if let Provenance::Capture { artifact } = &self.provenance {
            result["capture_tap"] = json!(artifact.source.tap);
            result["capture_validity"] = json!(artifact.source.validity);
        }
        Ok(())
    }

    pub(super) fn blind_source_digest(&self) -> Option<&str> {
        match &self.provenance {
            Provenance::Capture { artifact } if !artifact.context.provisional => {
                Some(&artifact.output_sha256)
            }
            Provenance::Audition {
                clock,
                output_sha256,
                ..
            } if !clock.provisional
                && !clock.partial_render
                && clock.audition_start_s.is_none() =>
            {
                Some(output_sha256)
            }
            _ => None,
        }
    }

    pub(super) fn register(&self, session_dir: &Path) -> Result<(), String> {
        Self::register_many(session_dir, std::slice::from_ref(self))
    }

    pub(super) fn register_many(session_dir: &Path, grants: &[Self]) -> Result<(), String> {
        let mut staged = BTreeMap::new();
        for grant in grants {
            let token = grant.token()?;
            let bytes =
                serde_json::to_vec(grant).map_err(|_| "Cannot encode native audio grant")?;
            if bytes.len() > MAX_GRANT_BYTES {
                return Err("Native audio provenance exceeds its metadata budget".into());
            }
            staged.insert(token, bytes);
        }
        let dir = session_dir.join(DIRECTORY);
        if dir.symlink_metadata().is_ok_and(|meta| !meta.is_dir()) {
            return Err("Cannot open native audio grant directory".into());
        }
        private_fs::ensure_dir(&dir).map_err(|_| "Cannot open native audio grant directory")?;
        trim_grants(session_dir, &dir, &staged)?;
        for (token, bytes) in staged {
            private_fs::write_atomic(&dir.join(format!("{token}.json")), &bytes)
                .map_err(|_| "Cannot register native audio grant".to_owned())?;
        }
        Ok(())
    }
}

pub(in crate::ai) fn reference_token(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(PREFIX)
        .filter(|token| is_token(token))
}

fn is_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn pinned_in_session(session_dir: &Path) -> Vec<String> {
    let Some(handle) = open_directory_handle(session_dir) else {
        return Vec::new();
    };
    let relative = Path::new(DIRECTORY).join(PIN_FILE);
    BoundedRegularFile::open_beneath_directory(session_dir, &handle, &relative, MAX_PIN_BYTES)
        .ok()
        .and_then(|pins| pins.read().ok())
        .and_then(|pins| serde_json::from_slice::<Vec<String>>(&pins).ok())
        .filter(|pins| pins.len() <= 2 && pins.iter().all(|token| is_token(token)))
        .unwrap_or_default()
}

pub(super) fn pinned_tokens(root: &Path, except: Option<&Path>) -> HashSet<String> {
    audition_archive::read_dirs(root)
        .flat_map(|workspace| audition_archive::read_dirs(&workspace))
        .filter(|dir| Some(dir.as_path()) != except)
        .flat_map(|dir| active_pins(root, &dir))
        .collect()
}

/// Old pin files do not reserve space after an artifact or its local grant
/// disappears. Reading samples still requires opening and verifying the grant.
pub(super) fn active_pins(root: &Path, session_dir: &Path) -> Vec<String> {
    pinned_in_session(session_dir)
        .into_iter()
        .filter(|token| {
            let grant = session_dir.join(DIRECTORY).join(format!("{token}.json"));
            let wav = audition_archive::render_dir(root).join(format!("{token}.wav"));
            let bytes = audition_archive::regular_len(&grant);
            (1..=MAX_GRANT_BYTES as u64).contains(&bytes)
                && audition_archive::regular_len(&wav) != 0
        })
        .collect()
}

fn trim_grants(
    session_dir: &Path,
    dir: &Path,
    staged: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let incoming = staged
        .keys()
        .filter(|token| audition_archive::regular_len(&dir.join(format!("{token}.json"))) == 0)
        .count();
    if incoming == 0 {
        return Ok(());
    }
    let mut grants = std::fs::read_dir(dir)
        .map_err(|_| "Cannot inspect native audio grants")?
        .take(MAX_GRANTS + 2)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Cannot inspect native audio grants")?;
    grants.retain(|entry| entry.file_name() != PIN_FILE);
    if grants.len() > MAX_GRANTS {
        return Err("Native audio grants exceed their session limit".into());
    }
    let retire = grants
        .len()
        .saturating_add(incoming)
        .saturating_sub(MAX_GRANTS);
    if retire != 0 {
        let root = session_dir
            .parent()
            .and_then(Path::parent)
            .ok_or("Missing native audio archive")?;
        let mut pinned = active_pins(root, session_dir);
        pinned.extend(super::blind_listening::pinned_tokens(
            root,
            Some(session_dir),
        ));
        grants.retain(|entry| {
            entry
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|token| {
                    is_token(token)
                        && !staged.contains_key(token)
                        && !pinned.iter().any(|pin| pin == token)
                })
        });
        grants.sort_by_cached_key(|entry| {
            let file = entry.path().with_extension("wav");
            let live = file.file_name().is_some_and(|name| {
                audition_archive::regular_len(&audition_archive::render_dir(root).join(name)) != 0
            });
            (
                live,
                entry.metadata().and_then(|meta| meta.modified()).ok(),
                entry.file_name(),
            )
        });
        if grants.len() < retire {
            return Err("Missing native audio grants to retire".into());
        }
        for oldest in &grants[..retire] {
            std::fs::remove_file(oldest.path())
                .map_err(|_| "Cannot retire the oldest native audio grant")?;
        }
    }
    Ok(())
}

pub(super) fn retain_audition(
    archive: &mut ArchiveSweep<'_>,
    session_dir: &Path,
    row: &mut Value,
    result: &mut Value,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let path = result["source_render"]
        .as_str()
        .ok_or("No native audition source")?;
    if row["input_audio"]["source_path"].as_str() != Some(path) {
        return Err("Audition source does not match the render handoff".into());
    }
    let path = Path::new(path);
    let _scratch = crate::commands::audition_scratch::pin_handoff(path)?
        .ok_or("Native audition has no live render handoff")?;
    let input = oc_audio::bounded_file::open_regular_no_follow(path)
        .map_err(|_| "Cannot open native audition")?;
    let grant = Grant::audition(&input, result)?;
    let Provenance::Audition {
        output_sha256,
        encoded_bytes,
        ..
    } = &grant.provenance
    else {
        return Err("Invalid audition provenance".into());
    };
    // The native file and the bounded listening clip share one archive budget.
    if *encoded_bytes
        > audition_archive::AUDITION_ARCHIVE_BUDGET
            - crate::commands::AUDITION_MAX_BASE64_BYTES as u64
    {
        return Err("Native audition and listening copy exceed the archive budget".into());
    }
    archive.retain_native(
        input,
        &grant.token()?,
        *encoded_bytes,
        output_sha256,
        None,
        cancel,
    )?;
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err("Native audition retention was cancelled".into());
    }
    grant.register(session_dir)?;
    grant.receipt(result)?;
    row["native_reference"] = result["native_reference"].clone();
    Ok(())
}

impl Store {
    fn load_native_grant(&self, session: &str, token: &str) -> Result<Grant, String> {
        let (session_dir, _) = self.find(session)?;
        let session_handle =
            open_directory_handle(&session_dir).ok_or("Missing native audio grant")?;
        let grant_path = Path::new(DIRECTORY).join(format!("{token}.json"));
        let bytes = BoundedRegularFile::open_beneath_directory(
            &session_dir,
            &session_handle,
            &grant_path,
            MAX_GRANT_BYTES,
        )
        .map_err(|_| "Native audio reference is unavailable in this conversation")?
        .read()?;
        let grant: Grant =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid native audio grant")?;
        if grant.token()? != token {
            return Err("Native audio grant changed".into());
        }
        Ok(grant)
    }

    pub(crate) fn native_audio_tool(
        &self,
        session: &str,
        reference: &str,
    ) -> Result<ToolId, String> {
        let token = reference_token(reference).ok_or("Invalid native audio reference")?;
        Ok(self.load_native_grant(session, token)?.tool())
    }

    pub(super) fn open_native_grant(
        &self,
        session: &str,
        reference: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(PathBuf, BoundedRegularFile, Grant), String> {
        let token = reference_token(reference).ok_or("Invalid native audio reference")?;
        let grant = self.load_native_grant(session, token)?;
        let path = self.native_artifact_path(token)?;
        let file = Self::open_native_artifact(&path, &grant, cancel)?;
        Ok((path, file, grant))
    }

    fn native_artifact_path(&self, token: &str) -> Result<PathBuf, String> {
        let path = audition_archive::render_dir(&self.root).join(format!("{token}.wav"));
        if path.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
            return Err("Invalid native audio archive file".into());
        }
        crate::commands::saved_audition_render_path(&self.root, &path)
            .map_err(|_| "Retained native audio expired".to_owned())
    }

    fn open_native_artifact(
        path: &Path,
        grant: &Grant,
        cancel: Option<&AtomicBool>,
    ) -> Result<BoundedRegularFile, String> {
        let file = match &grant.provenance {
            Provenance::Capture { artifact } => {
                if &crate::render_clock::read(path)? != artifact.as_ref() {
                    return Err("Native audio capture clock changed".into());
                }
                crate::render_clock::open_verified(path, artifact, cancel)?
            }
            Provenance::Audition {
                output_sha256,
                encoded_bytes,
                ..
            } => ArchiveSweep::open_native(path, *encoded_bytes, output_sha256, cancel)?,
        };
        if NativeAudioFormat::read(file.handle())? != grant.format {
            return Err("Retained native WAV format changed".into());
        }
        Ok(file)
    }

    pub(in crate::ai) fn verify_plan_audio(
        &self,
        session: &str,
        reference: &str,
        allows_origin: impl FnOnce(ToolId) -> bool,
        cancel: &AtomicBool,
    ) -> PlanAudioCheck {
        let check = || -> Result<PlanAudioCheck, String> {
            let token = reference_token(reference).ok_or("Invalid native audio reference")?;
            let grant = self.load_native_grant(session, token)?;
            if !allows_origin(grant.tool()) {
                return Ok(PlanAudioCheck::Unauthorized);
            }
            let path = self.native_artifact_path(token)?;
            let bytes = match &grant.provenance {
                Provenance::Capture { artifact } => artifact.encoded_bytes,
                Provenance::Audition { encoded_bytes, .. } => *encoded_bytes,
            };
            if bytes > MAX_PLAN_VERIFY_BYTES {
                let metadata = path.symlink_metadata().map_err(|error| error.to_string())?;
                if !metadata.is_file() || metadata.len() != bytes {
                    return Ok(PlanAudioCheck::Unavailable);
                }
                return Ok(PlanAudioCheck::Deferred);
            }
            Self::open_native_artifact(&path, &grant, Some(cancel))?;
            Ok(PlanAudioCheck::Verified)
        };
        check().unwrap_or(PlanAudioCheck::Unavailable)
    }

    /// Resolve a native reference for an existing path-based analysis worker.
    pub(super) fn native_render_path(
        &self,
        session: &str,
        reference: &str,
    ) -> Result<PathBuf, String> {
        self.open_native_grant(session, reference, None)
            .map(|(path, _, _)| path)
    }

    /// Run a path-based analysis only while the granted artifact has the same
    /// identity and metadata as the checked handle.
    pub(crate) fn with_native_render<T>(
        &self,
        session: &str,
        reference: &str,
        cancel: &AtomicBool,
        analyze: impl FnOnce(&Path) -> Result<T, String>,
    ) -> Result<T, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Native audio analysis was cancelled".into());
        }
        let (path, file, _) = self.open_native_grant(session, reference, Some(cancel))?;
        let changed = || "Native audio changed during analysis".to_owned();
        let stamp = FileStamp::read(file.handle()).map_err(|_| changed())?;
        let check = || {
            if FileStamp::read_path_metadata(&path).ok() != Some(stamp)
                || crate::render_clock::check_unchanged(&file).is_err()
            {
                return Err(changed());
            }
            Ok(())
        };
        check()?;
        let result = analyze(&path)?;
        check()?;
        if cancel.load(Ordering::Acquire) {
            return Err("Native audio analysis was cancelled".into());
        }
        Ok(result)
    }

    pub(super) fn native_receipt(
        &self,
        session: &str,
        reference: &str,
        result: &mut Value,
    ) -> Result<(), String> {
        let (_, _, grant) = self.open_native_grant(session, reference, None)?;
        grant.receipt(result)
    }

    /// Read an exact page from the verified artifact without downmixing or resampling.
    pub(crate) fn terminal_native_audio(
        &self,
        session: &str,
        reference: &str,
        start_frame: u64,
        frame_count: usize,
        cancel: &AtomicBool,
    ) -> Result<NativeAudioPage, String> {
        if !(1..=MAX_PAGE_SAMPLES).contains(&frame_count) || cancel.load(Ordering::Acquire) {
            return Err("Invalid or cancelled native audio page".into());
        }
        let (_, opened, grant) = self.open_native_grant(session, reference, Some(cancel))?;
        let format = grant.format;
        let channels = usize::from(format.channels);
        if start_frame >= format.frames || channels == 0 || channels > MAX_PAGE_SAMPLES {
            return Err("Native audio page starts outside the retained frame span".into());
        }
        let frames = frame_count
            .min(MAX_PAGE_SAMPLES / channels)
            .min((format.frames - start_frame) as usize);
        let mut file = opened
            .handle()
            .try_clone()
            .map_err(|_| "Cannot read native WAV")?;
        file.rewind().map_err(|_| "Cannot read native WAV")?;
        let mut wav = oc_engine::wav::open_file_reader(file).map_err(|_| "Invalid native WAV")?;
        wav.seek(u32::try_from(start_frame).map_err(|_| "Invalid native audio frame")?)
            .map_err(|_| "Cannot seek to native audio frame")?;
        let count = frames * channels;
        let samples = match format.encoding {
            NativeEncoding::Float32 => {
                NativeSamples::Float(read_samples(wav.samples::<f32>(), count, cancel)?)
            }
            _ => NativeSamples::Pcm(read_samples(wav.samples::<i32>(), count, cancel)?),
        };
        crate::render_clock::check_unchanged(&opened)?;
        let end = start_frame + frames as u64;
        Ok(NativeAudioPage {
            format,
            clock: grant.clock(reference_token(reference).ok_or("Invalid native audio reference")?),
            start_frame,
            end_frame_exclusive: end,
            next_frame: (end < format.frames).then_some(end),
            samples,
        })
    }

    /// Replace this conversation's pin set atomically after verifying every capture in the pair.
    pub(crate) fn pin_native_audio(
        &self,
        session: &str,
        references: &[String],
    ) -> Result<(), String> {
        let tokens = checked_tokens(references)?;
        let _lock = self.mutation_lock()?;
        let (session_dir, _) = self.find(session)?;
        for reference in references {
            self.open_native_grant(session, reference, None)?;
        }
        let mut protected = pinned_tokens(&self.root, Some(&session_dir));
        protected.extend(tokens.iter().map(|token| (*token).to_owned()));
        let mut paths: HashSet<_> = protected
            .iter()
            .map(|token| audition_archive::render_dir(&self.root).join(format!("{token}.wav")))
            .collect();
        paths.extend(super::blind_listening::pinned_paths(&self.root, None));
        let bytes = audition_archive::pinned_bytes(&paths);
        if bytes
            > audition_archive::AUDITION_ARCHIVE_BUDGET
                - crate::commands::AUDITION_MAX_BASE64_BYTES as u64
        {
            return Err("Pinning this native audio would exceed the archive budget".into());
        }
        write_pins(&session_dir, &tokens)
    }

    pub(crate) fn release_native_audio(
        &self,
        session: &str,
        references: &[String],
    ) -> Result<(), String> {
        let tokens = checked_tokens(references)?;
        let _lock = self.mutation_lock()?;
        let (session_dir, _) = self.find(session)?;
        let directory = session_dir.join(DIRECTORY);
        let Ok(metadata) = directory.symlink_metadata() else {
            return Ok(());
        };
        if !metadata.is_dir() {
            return Err("Invalid native audio grant directory".into());
        }
        let mut pinned = pinned_in_session(&session_dir);
        let before = pinned.len();
        pinned.retain(|pin| !tokens.contains(&pin.as_str()));
        if pinned.len() != before {
            write_pins(
                &session_dir,
                &pinned.iter().map(String::as_str).collect::<Vec<_>>(),
            )?;
        }
        for token in tokens {
            match std::fs::remove_file(directory.join(format!("{token}.json"))) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("Cannot release native audio grant".into()),
            }
        }
        Ok(())
    }
}

fn checked_tokens(references: &[String]) -> Result<Vec<&str>, String> {
    if !(1..=2).contains(&references.len()) {
        return Err("Choose one native audio reference or a pair".into());
    }
    let mut tokens = references
        .iter()
        .map(|reference| reference_token(reference).ok_or("Invalid native audio reference"))
        .collect::<Result<Vec<_>, _>>()?;
    tokens.sort_unstable();
    tokens.dedup();
    Ok(tokens)
}

fn write_pins(session_dir: &Path, tokens: &[&str]) -> Result<(), String> {
    let bytes = serde_json::to_vec(tokens).map_err(|_| "Cannot encode native audio pins")?;
    private_fs::write_atomic(&session_dir.join(DIRECTORY).join(PIN_FILE), &bytes)
        .map_err(|_| "Cannot save native audio pins".into())
}

fn read_samples<T>(
    mut samples: impl Iterator<Item = hound::Result<T>>,
    count: usize,
    cancel: &AtomicBool,
) -> Result<Vec<T>, String> {
    let mut page = Vec::with_capacity(count);
    while page.len() < count {
        if page.len() % 4096 == 0 && cancel.load(Ordering::Acquire) {
            return Err("Native audio read was cancelled".into());
        }
        page.push(
            samples
                .next()
                .ok_or("Truncated native audio")?
                .map_err(|_| "Invalid native PCM")?,
        );
    }
    Ok(page)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::render_clock::{
        self, DependencyScope, FrameSpan, MANIFEST_SCHEMA, ManifestArtifact, RenderClock,
        RenderManifest, RenderSource, RenderTap, RenderValidity,
    };

    pub(crate) fn capture(workspace: &Path, revision: u64, rows: usize) -> (PathBuf, String) {
        let samples = [0.25, -0.5, 1.125, -0.875, -0.25, 0.375];
        capture_with_samples(workspace, revision, rows, &samples)
    }

    fn capture_with_samples(
        workspace: &Path,
        revision: u64,
        rows: usize,
        samples: &[f32],
    ) -> (PathBuf, String) {
        let mix = workspace.join(format!("mix-{revision}.wav"));
        let mut artifacts = Vec::new();
        for index in 0..=rows {
            let track_index = index.checked_sub(1);
            let path = track_index.map_or_else(
                || mix.clone(),
                |row| workspace.join(format!("row-{revision}-{row}.wav")),
            );
            oc_engine::wav::write_stereo_f32_wav(&path, samples, 48_000).unwrap();
            let (digest, bytes) = render_clock::fingerprint(&path, None).unwrap();
            artifacts.push(ManifestArtifact {
                file: Some(path.file_name().unwrap().to_string_lossy().into_owned()),
                source: RenderSource {
                    tap: if track_index.is_none() {
                        RenderTap::MasterOutput
                    } else {
                        RenderTap::VisibleRowTrackOutputs
                    },
                    validity: RenderValidity::Present,
                    track_index,
                    bus: None,
                    detector: None,
                    stage: None,
                    owner_id: track_index.map(|row| row as u64 + 10),
                    outputs: Vec::new(),
                    attribution_limits: Vec::new(),
                    mix_sum_member: false,
                },
                output_sha256: Some(digest),
                encoded_bytes: Some(bytes),
                dependencies: None,
            });
        }
        let span = FrameSpan {
            start_frame: 480,
            end_frame_exclusive: 480 + (samples.len() / 2) as u64,
        };
        let manifest = RenderManifest {
            schema: MANIFEST_SCHEMA.into(),
            context: RenderClock {
                capture_id: format!("capture-{revision}"),
                project_id: "a".repeat(64),
                revision,
                content_epoch: revision + 1,
                dsl_sha: "b".repeat(64),
                musical_clock_sha256: Some("c".repeat(64)),
                musical_grid: None,
                provisional: false,
                dependency_scope: DependencyScope::Document,
                sample_rate: 48_000,
                channels: 2,
                requested: span,
                realized: span,
                project_origin_frame: 0,
                file_start_frame: 0,
                timing: Default::default(),
                warmup_frames: 0,
                zero_padded_frames: 0,
                plugin_pre_roll_seconds: 0.0,
                partial_render: false,
            },
            artifacts,
        };
        let digest = render_clock::write(&render_clock::manifest_path(&mix), &manifest).unwrap();
        (mix, digest)
    }

    #[test]
    fn plan_evidence_defers_large_audio_hashing_until_actual_access() {
        use std::io::{SeekFrom, Write};

        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let session = store.create(None, None, None, None).unwrap();
        let cancel = AtomicBool::new(false);
        let samples = vec![0.25; MAX_PLAN_VERIFY_BYTES as usize / std::mem::size_of::<f32>() + 2];
        let (wav, sha) = capture_with_samples(&workspace, 7, 0, &samples);
        let receipt = store
            .retain_render_set(&session.id, &workspace, &wav, &sha, &cancel)
            .unwrap();
        let reference = receipt["native_reference"].as_str().unwrap();
        let render_only = |tool| tool == ToolId::RenderRange;
        let audition_only = |tool| tool == ToolId::AuditionRange;
        assert_eq!(
            store.native_audio_tool(&session.id, reference),
            Ok(ToolId::RenderRange)
        );
        assert_eq!(
            store.verify_plan_audio(&session.id, reference, audition_only, &cancel),
            PlanAudioCheck::Unauthorized
        );
        assert_eq!(
            store.verify_plan_audio(&session.id, reference, render_only, &cancel),
            PlanAudioCheck::Deferred
        );
        assert!(
            store
                .terminal_native_audio(&session.id, reference, 0, 1, &cancel)
                .is_ok()
        );

        let archive = store
            .native_artifact_path(reference_token(reference).unwrap())
            .unwrap();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&archive)
            .unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(&[0]).unwrap();
        drop(file);
        assert_eq!(
            store.verify_plan_audio(&session.id, reference, render_only, &cancel),
            PlanAudioCheck::Deferred
        );
        assert!(
            store
                .terminal_native_audio(&session.id, reference, 0, 1, &cancel)
                .is_err()
        );

        std::fs::remove_file(archive).unwrap();
        assert_eq!(
            store.verify_plan_audio(&session.id, reference, render_only, &cancel),
            PlanAudioCheck::Unavailable
        );
        assert_eq!(
            store.verify_plan_audio(&session.id, reference, audition_only, &cancel),
            PlanAudioCheck::Unauthorized
        );
    }

    #[test]
    fn native_capture_prioritizes_the_seventeenth_row_and_reports_omissions() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let meta = store
            .create(None, None, Some("Native capture"), None)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let (mix, digest) = capture(&workspace, 7, 17);
        let result = store
            .retain_render_set_prioritized(&meta.id, &workspace, &mix, &digest, &[16, 40], &cancel)
            .unwrap();
        let rows = result["retained_sources"].as_array().unwrap();
        assert_eq!(rows.len(), 16);
        assert_eq!(rows[0]["track_index"], 16);
        assert_eq!(rows[0]["clock"]["capture_id"], "capture-7");
        assert_eq!(rows[0]["clock"]["content_epoch"], 8);
        assert_eq!(rows[0]["native_format"]["sample_rate"], 48_000);
        let statuses = result["retention_manifest"].as_array().unwrap();
        assert!(
            statuses
                .iter()
                .any(|row| row["track_index"] == 15 && row["status"] == "row_limit")
        );
        assert!(
            statuses
                .iter()
                .any(|row| row["track_index"] == 40 && row["status"] == "capture_not_found")
        );
        assert_eq!(result["retention_limited"], true);
    }

    #[test]
    fn bus_returns_precede_preferred_rows_and_keep_session_bound_provenance() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let session = store
            .create(None, None, Some("Bus captures"), None)
            .unwrap();
        let other = store
            .create(None, None, Some("Other session"), None)
            .unwrap();
        let (mix, sha) = capture(&workspace, 7, 17);
        let manifest_path = render_clock::manifest_path(&mix);
        let mut manifest = render_clock::read_manifest(&manifest_path, &sha).unwrap();
        for (index, (name, validity)) in [
            ("Z room", RenderValidity::Present),
            ("A return", RenderValidity::Present),
            ("Unavailable", RenderValidity::Absent),
            ("Partial", RenderValidity::Partial),
            ("Muted", RenderValidity::Muted),
            ("Muted unavailable", RenderValidity::Muted),
        ]
        .into_iter()
        .enumerate()
        {
            let mut entry = manifest.artifacts[0].clone();
            entry.source.tap = RenderTap::BusOutput;
            entry.source.track_index = None;
            entry.source.owner_id = Some(400 + index as u64);
            entry.source.bus = Some(name.into());
            entry.source.validity = validity;
            entry.source.attribution_limits = vec![render_clock::AttributionLimit::BusOrSend];
            if validity == RenderValidity::Absent || name == "Muted unavailable" {
                entry.file = None;
                entry.output_sha256 = None;
                entry.encoded_bytes = None;
            } else {
                let file = format!("bus-{index}.wav");
                let path = workspace.join(&file);
                if validity == RenderValidity::Muted {
                    oc_engine::wav::write_stereo_f32_wav(&path, &[0.0; 6], 48_000).unwrap();
                    let (digest, bytes) = render_clock::fingerprint(&path, None).unwrap();
                    entry.output_sha256 = Some(digest);
                    entry.encoded_bytes = Some(bytes);
                } else {
                    std::fs::copy(&mix, &path).unwrap();
                }
                entry.file = Some(file);
            }
            manifest.artifacts.push(entry);
        }
        for input in [1, 2] {
            let mut entry = manifest.artifacts[0].clone();
            let file = format!("detector-{input}.wav");
            std::fs::copy(&mix, workspace.join(&file)).unwrap();
            entry.file = Some(file);
            entry.source.tap = RenderTap::DetectorInput;
            entry.source.detector = Some(format!("bus(room).fx(duck).sidechain{input}"));
            entry.source.owner_id = Some(414);
            entry.source.attribution_limits = vec![render_clock::AttributionLimit::DetectorFeed];
            manifest.artifacts.push(entry);
        }
        let sha = render_clock::write(&manifest_path, &manifest).unwrap();
        let cancel = AtomicBool::new(false);
        let result = store
            .retain_render_set_prioritized(&session.id, &workspace, &mix, &sha, &[16], &cancel)
            .unwrap();
        let sources = result["retained_sources"].as_array().unwrap();
        assert_eq!(sources.len(), 16);
        assert_eq!(sources[0]["bus"], "Z room");
        assert_eq!(sources[1]["bus"], "A return");
        assert_eq!(sources[2]["bus"], "Muted");
        assert_eq!(sources[2]["validity"], "muted");
        assert_eq!(sources[2]["capture_validity"], "muted");
        let muted_ref = sources[2]["native_reference"].as_str().unwrap();
        let muted = store
            .terminal_native_audio(&session.id, muted_ref, 0, 3, &cancel)
            .unwrap();
        assert!(matches!(muted.samples, NativeSamples::Float(samples) if samples == [0.0; 6]));
        for (index, input) in [1, 2].into_iter().enumerate() {
            let source = &sources[index + 3];
            assert_eq!(source["tap"], "detector_input");
            assert_eq!(
                source["detector"],
                format!("bus(room).fx(duck).sidechain{input}")
            );
            assert_eq!(source["owner_id"], 414);
            assert_eq!(source["requested"], true);
            assert_eq!(source["status"], "retained");
            assert_eq!(source["attribution_limits"], json!(["detector_feed"]));
        }
        assert_eq!(sources[5]["track_index"], 16);
        for source in &sources[..2] {
            assert_eq!(source["tap"], "bus_output");
            assert_eq!(source["capture_tap"], "bus_output");
            assert_eq!(source["status"], "retained");
            assert_eq!(source["requested"], true);
            assert_eq!(source["attribution_limits"], json!(["bus_or_send"]));
            assert!(source["track_index"].is_null());
        }
        let reference = sources[0]["native_reference"].as_str().unwrap();
        assert_ne!(
            sources[0]["native_reference"],
            sources[1]["native_reference"]
        );
        let native = store.native_render_path(&session.id, reference).unwrap();
        assert_eq!(
            render_clock::read(&native).unwrap().source.bus_identity(),
            Some((400, "Z room"))
        );
        assert!(store.native_render_path(&other.id, reference).is_err());
        let statuses = result["retention_manifest"].as_array().unwrap();
        for (name, status) in [
            ("Unavailable", "tap_unavailable"),
            ("Partial", "partial_capture"),
            ("Muted unavailable", "tap_unavailable"),
        ] {
            let bus = statuses.iter().find(|row| row["bus"] == name).unwrap();
            assert_eq!(bus["status"], status);
            assert_eq!(bus["requested"], true);
        }
        assert_eq!(result["retention_limited"], true);

        let first_detector = manifest.artifacts.len() - 2;
        let first_bus = first_detector - 6;
        let detector = manifest.artifacts[first_detector].source.clone();
        for inconsistent in [
            RenderSource {
                detector: Some("room.fx(duck).sidechain1".into()),
                stage: None,
                ..detector.clone()
            },
            RenderSource {
                detector: Some("bus(room).fx(duck).sidechain2".into()),
                stage: None,
                ..detector.clone()
            },
            RenderSource {
                detector: Some("bus(room)".into()),
                stage: None,
                ..detector.clone()
            },
            RenderSource {
                owner_id: None,
                ..detector.clone()
            },
            RenderSource {
                bus: Some("room".into()),
                ..detector
            },
        ] {
            let mut invalid = manifest.clone();
            invalid.artifacts[first_detector].source = inconsistent;
            let sha = render_clock::write(&manifest_path, &invalid).unwrap();
            assert!(render_clock::read_manifest(&manifest_path, &sha).is_err());
        }
        let some_bus = manifest.artifacts[first_bus].clone();
        for inconsistent in [
            RenderSource {
                validity: RenderValidity::Absent,
                ..some_bus.source.clone()
            },
            RenderSource {
                owner_id: None,
                ..some_bus.source.clone()
            },
            RenderSource {
                track_index: Some(17),
                ..some_bus.source.clone()
            },
            RenderSource {
                bus: Some("A return".into()),
                ..some_bus.source.clone()
            },
            RenderSource {
                owner_id: Some(401),
                ..some_bus.source.clone()
            },
            RenderSource {
                tap: RenderTap::MasterOutput,
                ..some_bus.source.clone()
            },
        ] {
            let mut invalid = manifest.clone();
            invalid.artifacts[first_bus].source = inconsistent;
            let sha = render_clock::write(&manifest_path, &invalid).unwrap();
            assert!(render_clock::read_manifest(&manifest_path, &sha).is_err());
        }
        let mut invalid = manifest.clone();
        invalid.artifacts[first_bus].file = invalid.artifacts[0].file.clone();
        let sha = render_clock::write(&manifest_path, &invalid).unwrap();
        assert!(render_clock::read_manifest(&manifest_path, &sha).is_err());
    }

    #[test]
    fn manifest_bounds_buses_and_detectors_together() {
        let workspace = tempfile::tempdir().unwrap();
        let (mix, digest) = capture(workspace.path(), 1, 1);
        let manifest_path = render_clock::manifest_path(&mix);
        let mut manifest = render_clock::read_manifest(&manifest_path, &digest).unwrap();
        let row = manifest.artifacts[1].clone();
        for index in 1..render_clock::MAX_ROWS {
            let mut entry = row.clone();
            entry.file = Some(format!("row-{index}.wav"));
            entry.source.track_index = Some(index);
            manifest.artifacts.push(entry);
        }
        let bus = |index| {
            let mut entry = row.clone();
            entry.file = Some(format!("bus-{index}.wav"));
            entry.source.tap = RenderTap::BusOutput;
            entry.source.track_index = None;
            entry.source.bus = Some(format!("return {index}"));
            entry.source.owner_id = Some(200 + index as u64);
            entry
        };
        manifest
            .artifacts
            .extend((0..render_clock::MAX_EXPLICIT_TAPS).map(bus));
        let sha = render_clock::write(&manifest_path, &manifest).unwrap();
        assert!(render_clock::read_manifest(&manifest_path, &sha).is_ok());
        manifest.artifacts.remove(1);
        let mut detector = bus(render_clock::MAX_EXPLICIT_TAPS);
        detector.source.tap = RenderTap::DetectorInput;
        detector.source.bus = None;
        detector.source.detector = Some("master.fx1.sidechain1".into());
        manifest.artifacts.push(detector);
        let sha = render_clock::write(&manifest_path, &manifest).unwrap();
        assert!(render_clock::read_manifest(&manifest_path, &sha).is_err());
    }

    #[test]
    fn partial_capture_retains_diagnostics_without_native_grants() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let session = store
            .create(None, None, Some("Partial capture"), None)
            .unwrap();
        let (mix, sha) = capture(&workspace, 7, 1);
        let path = render_clock::manifest_path(&mix);
        let mut manifest = render_clock::read_manifest(&path, &sha).unwrap();
        manifest.artifacts[1].source.validity = RenderValidity::Partial;
        let cancel = AtomicBool::new(false);
        let retain = |manifest: &RenderManifest| {
            let sha = render_clock::write(&path, manifest).unwrap();
            store
                .retain_render_set(&session.id, &workspace, &mix, &sha, &cancel)
                .unwrap()
        };
        let result = retain(&manifest);
        assert!(result["native_reference"].is_string());
        assert_eq!(result["retained_sources"], json!([]));
        assert_eq!(result["retention_limited"], true);
        assert_eq!(result["retention_manifest"][1]["status"], "partial_capture");

        manifest.context.partial_render = true;
        let result = retain(&manifest);
        assert!(result.get("source_render").is_none());
        assert!(result.get("native_reference").is_none());
        assert_eq!(result["retained_sources"], json!([]));
        assert_eq!(result["retention_limited"], true);
        assert_eq!(result["retention_manifest"][0]["tap"], "master_output");
        assert_eq!(result["retention_manifest"][0]["validity"], "partial");
        assert_eq!(result["retention_manifest"][0]["status"], "partial_capture");
        assert_eq!(result["retention_manifest"][1]["status"], "partial_capture");
        assert!(
            mix.is_file(),
            "partial workspace capture remains inspectable"
        );
    }

    #[test]
    fn native_pages_keep_float_headroom_and_provenance_across_revisions() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let first = store.create(None, None, Some("Parent"), None).unwrap();
        let other = store
            .create(None, None, Some("Other conversation"), None)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let retain = |session: &str, revision| {
            let (mix, digest) = capture(&workspace, revision, 0);
            store
                .retain_render_set(session, &workspace, &mix, &digest, &cancel)
                .unwrap()
        };
        let parent = retain(&first.id, 7);
        let candidate = retain(&first.id, 8);
        let parent_ref = parent["native_reference"].as_str().unwrap().to_owned();
        let candidate_ref = candidate["native_reference"].as_str().unwrap().to_owned();
        assert_ne!(parent_ref, candidate_ref);
        assert!(
            store
                .terminal_native_audio(&other.id, &parent_ref, 0, 3, &cancel)
                .is_err()
        );
        let page = store
            .terminal_native_audio(&first.id, &parent_ref, 1, 1, &cancel)
            .unwrap();
        assert_eq!(page.start_frame, 1);
        assert_eq!(page.next_frame, Some(2));
        assert_eq!(page.clock["revision"], 7);
        assert_eq!(page.format.channels, 2);
        assert!(
            matches!(&page.samples, NativeSamples::Float(samples) if samples == &[1.125, -0.875])
        );
        assert!(
            store
                .terminal_native_audio(&first.id, "native:../other.wav", 0, 1, &cancel)
                .is_err()
        );
        cancel.store(true, Ordering::Release);
        assert!(
            store
                .terminal_native_audio(&first.id, &parent_ref, 0, 3, &cancel)
                .is_err()
        );
        cancel.store(false, Ordering::Release);

        let shared = retain(&other.id, 7);
        assert_eq!(shared["native_reference"], parent_ref);
        let (first_dir, _) = store.find(&first.id).unwrap();
        let pair = [parent_ref.clone(), candidate_ref.clone()];
        store.pin_native_audio(&first.id, &pair).unwrap();
        let first_pin = reference_token(&parent_ref).unwrap();
        let later_pin = reference_token(&candidate_ref).unwrap();
        assert_eq!(pinned_in_session(&first_dir).len(), 2);
        assert!(pinned_tokens(store.root(), None).contains(first_pin));
        store
            .release_native_audio(&first.id, std::slice::from_ref(&parent_ref))
            .unwrap();
        assert_eq!(pinned_in_session(&first_dir), [later_pin]);
        assert!(
            store
                .terminal_native_audio(&first.id, &parent_ref, 0, 3, &cancel)
                .is_err()
        );
        assert!(
            store
                .terminal_native_audio(&other.id, &parent_ref, 0, 3, &cancel)
                .is_ok()
        );

        let tampered = Path::new(candidate["source_render"].as_str().unwrap());
        let mut changed = std::fs::read(tampered).unwrap();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(tampered, changed).unwrap();
        assert!(
            store
                .terminal_native_audio(&first.id, &candidate_ref, 0, 3, &cancel)
                .is_err()
        );
        std::fs::remove_file(tampered).unwrap();
        assert!(
            store
                .terminal_native_audio(&first.id, &candidate_ref, 0, 3, &cancel)
                .unwrap_err()
                .contains("expired")
        );
    }

    #[test]
    fn over_budget_pair_does_not_replace_existing_pins_and_stale_grants_release_space() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = folder.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let prior = store.create(None, None, Some("Prior pins"), None).unwrap();
        let pair = store
            .create(None, None, Some("Replacement pair"), None)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let retain = |session: &str, revision| {
            let (mix, digest) = capture(&workspace, revision, 0);
            store
                .retain_render_set(session, &workspace, &mix, &digest, &cancel)
                .unwrap()
        };
        let oversized = retain(&prior.id, 17);
        let parent = retain(&pair.id, 18);
        let candidate = retain(&pair.id, 19);
        let prior_ref = oversized["native_reference"].as_str().unwrap().to_owned();
        let parent_ref = parent["native_reference"].as_str().unwrap().to_owned();
        let candidate_ref = candidate["native_reference"].as_str().unwrap().to_owned();
        store
            .pin_native_audio(&prior.id, std::slice::from_ref(&prior_ref))
            .unwrap();
        store
            .pin_native_audio(&pair.id, std::slice::from_ref(&parent_ref))
            .unwrap();
        let limit = audition_archive::AUDITION_ARCHIVE_BUDGET
            - crate::commands::AUDITION_MAX_BASE64_BYTES as u64;
        std::fs::OpenOptions::new()
            .write(true)
            .open(oversized["source_render"].as_str().unwrap())
            .unwrap()
            .set_len(limit)
            .unwrap();
        let pair_refs = [parent_ref.clone(), candidate_ref];
        assert!(
            store
                .pin_native_audio(&pair.id, &pair_refs)
                .unwrap_err()
                .contains("budget")
        );
        let (pair_dir, _) = store.find(&pair.id).unwrap();
        assert_eq!(
            pinned_in_session(&pair_dir),
            [reference_token(&parent_ref).unwrap()]
        );
        assert!(
            audition_archive::archived_bytes(store.root())
                <= audition_archive::AUDITION_ARCHIVE_BUDGET
        );

        let (prior_dir, _) = store.find(&prior.id).unwrap();
        let prior_token = reference_token(&prior_ref).unwrap();
        std::fs::remove_file(
            prior_dir
                .join(DIRECTORY)
                .join(format!("{prior_token}.json")),
        )
        .unwrap();
        assert!(active_pins(store.root(), &prior_dir).is_empty());
        store.pin_native_audio(&pair.id, &pair_refs).unwrap();
        assert_eq!(pinned_in_session(&pair_dir).len(), 2);
        assert!(
            store
                .terminal_native_audio(&prior.id, &prior_ref, 0, 1, &cancel)
                .is_err()
        );
    }
}
