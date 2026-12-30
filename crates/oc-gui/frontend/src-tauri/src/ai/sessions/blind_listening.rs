//! The private order and raw-source holds for blind comparison.

use super::{Store, audition_archive, native_audio};
use crate::{
    agent_api::ToolError,
    agent_tools::audio_analysis::{BlindChannel, BlindCommand, BlindPreference, BlindPrepare},
    commands::{self, AuditionChannel, ListeningMatch},
};
use base64::Engine as _;
use oc_audio::bounded_file::{BoundedRegularFile, FileStamp};
use oc_engine::analysis::{
    ComparisonCancellation, ComparisonInput, ComparisonWindow, OpenedComparisonSource,
    read_open_listening_pair_cancellable,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(5 * 60);
const MAX_PAIRS: usize = 8;
const PIN_BUDGET: u64 =
    audition_archive::AUDITION_ARCHIVE_BUDGET - commands::AUDITION_MAX_BASE64_BYTES as u64;
static PAIRS: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Authority<'a> {
    Panel(&'a str),
    Terminal(&'a str),
}

impl Authority<'_> {
    fn owner(self) -> String {
        match self {
            Self::Panel(incarnation) => format!("panel:{incarnation}"),
            Self::Terminal(binding) => format!("terminal:{binding}"),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    root: PathBuf,
    session_dir: PathBuf,
    project: Option<super::BoundProject>,
    owner: String,
}

#[derive(Clone)]
struct Pending {
    expires: Instant,
    scope: Scope,
    id: String,
    // Source order corresponds to playback labels A and B only in this entry.
    takes: [Take; 2],
    delivered: Delivered,
    clips: Arc<[commands::AuditionAudio; 2]>,
}

impl Pending {
    fn playback(&self) -> Value {
        json!({"blind": {
            "status": "awaiting_judgment", "pair_id": self.id,
            "expires_in_seconds": self.expires.saturating_duration_since(Instant::now()).as_secs(),
            "match_verified": true, "delivered_format": self.delivered,
            "a_audio": self.clips[0], "b_audio": self.clips[1],
        }})
    }
}

#[derive(Clone, Serialize)]
struct Delivered {
    sample_rate: u32,
    channels: u16,
    frames: usize,
    nyquist_hz: f64,
    encoding: &'static str,
    channel_selection: &'static str,
}

#[derive(Clone, Serialize)]
struct Take {
    source_role: &'static str,
    source_reference: String,
    source_sha256: String,
    #[serde(skip)]
    private_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_provenance: Option<Value>,
    source_sample_rate: u32,
    source_nyquist_hz: f64,
    source_channels: Option<usize>,
    source_start_frame: u64,
    source_end_frame_exclusive: u64,
    delivered_band_ceiling_hz: f64,
    delivery_channel_support: &'static str,
    #[serde(flatten)]
    playback: PlaybackEvidence,
}

#[derive(Clone, Serialize)]
struct PlaybackEvidence {
    delivered_sha256: String,
    gain_db: f64,
    measured_lufs: f64,
}

struct Source {
    path: PathBuf,
    file: BoundedRegularFile,
    stamp: FileStamp,
    sha256: String,
    provenance: Option<Value>,
}

impl Source {
    fn open(
        store: &Store,
        session: &str,
        reference: &str,
        cancel: &AtomicBool,
    ) -> Result<Self, ToolError> {
        check_cancel(cancel)?;
        let (path, file, sha256, provenance) = if reference.starts_with("native:") {
            let (path, file, grant) = store
                .open_native_grant(session, reference, Some(cancel))
                .map_err(|_| source_error(cancel))?;
            let sha256 = grant
                .blind_source_digest()
                .ok_or_else(|| source_error(cancel))?
                .to_owned();
            let mut receipt = json!({});
            grant
                .receipt(&mut receipt)
                .map_err(|_| source_error(cancel))?;
            (path, file, sha256, Some(receipt))
        } else {
            let path = store
                .terminal_render(session, reference)
                .map_err(|_| source_error(cancel))?;
            // Imported references are named by a digest of the retained bytes.
            // A format-converted audition instead needs its native grant.
            let sha256 = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| crate::project_data::is_sha256(stem))
                .ok_or_else(|| source_error(cancel))?
                .to_owned();
            let file = audition_archive::ArchiveSweep::open_native(
                &path,
                audition_archive::regular_len(&path),
                &sha256,
                Some(cancel),
            )
            .map_err(|_| source_error(cancel))?;
            (path, file, sha256, None)
        };
        let stamp = FileStamp::read(file.handle()).map_err(|_| source_error(cancel))?;
        let source = Self {
            path,
            file,
            stamp,
            sha256,
            provenance,
        };
        source.check(cancel)?;
        Ok(source)
    }

    fn check(&self, cancel: &AtomicBool) -> Result<(), ToolError> {
        check_cancel(cancel)?;
        if FileStamp::read_path_metadata(&self.path).ok() != Some(self.stamp)
            || crate::render_clock::check_unchanged(&self.file).is_err()
        {
            return Err(source_error(cancel));
        }
        Ok(())
    }

    fn check_grant(
        &self,
        store: &Store,
        session: &str,
        reference: &str,
        cancel: &AtomicBool,
    ) -> Result<(), ToolError> {
        self.check(cancel)?;
        if self.provenance.is_some() {
            store
                .native_audio_tool(session, reference)
                .map_err(|_| source_error(cancel))?;
        }
        Ok(())
    }

    fn take(
        self,
        role: &'static str,
        reference: String,
        input: &ComparisonInput,
        delivered: &Delivered,
        playback: PlaybackEvidence,
    ) -> Take {
        let rate = input.buffer.sample_rate;
        let nyquist = f64::from(rate) / 2.0;
        let start = (input.start_s * f64::from(rate)).round() as u64;
        let channels = (!input.decoded_to_stereo).then_some(input.buffer.channels.len());
        let support = match (channels, delivered.channel_selection) {
            (None, _) => "source_channels_unknown",
            (Some(1), "stereo") => "duplicated_mono",
            (Some(1), "right") => "mono_used_for_right",
            (Some(1), _) => "mono",
            (Some(_), "mono") => "left_right_fold",
            (Some(_), "left") => "left_only",
            (Some(_), "right") => "right_only",
            _ => "left_and_right",
        };
        Take {
            source_role: role,
            source_reference: reference,
            source_sha256: self.sha256,
            private_path: self.path,
            native_provenance: self.provenance,
            source_sample_rate: rate,
            source_nyquist_hz: nyquist,
            source_channels: channels,
            source_start_frame: start,
            source_end_frame_exclusive: start.saturating_add(input.buffer.frames() as u64),
            delivered_band_ceiling_hz: delivered.nyquist_hz.min(nyquist),
            delivery_channel_support: support,
            playback,
        }
    }
}

fn lock_pairs() -> MutexGuard<'static, Vec<Pending>> {
    let mut pairs = PAIRS.lock().unwrap_or_else(|error| error.into_inner());
    let now = Instant::now();
    pairs.retain(|pair| now < pair.expires);
    pairs
}

pub(super) fn pinned_paths(root: &Path, session_dir: Option<&Path>) -> HashSet<PathBuf> {
    lock_pairs()
        .iter()
        .filter(|pair| {
            pair.scope.root == root && session_dir.is_none_or(|dir| dir == pair.scope.session_dir)
        })
        .flat_map(|pair| pair.takes.iter().map(|take| take.private_path.clone()))
        .collect()
}

pub(super) fn pinned_tokens(root: &Path, session_dir: Option<&Path>) -> HashSet<String> {
    pinned_paths(root, session_dir)
        .iter()
        .filter_map(|path| path.file_stem()?.to_str().map(str::to_owned))
        .collect()
}

fn unavailable() -> ToolError {
    ToolError::new(
        "blind_listening.unavailable",
        "The blind listening pair is unavailable or expired.",
    )
}

fn cancelled() -> ToolError {
    ToolError::new(
        "blind_listening.cancelled",
        "Blind listening was cancelled.",
    )
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ToolError> {
    if cancel.load(Ordering::Acquire) {
        Err(cancelled())
    } else {
        Ok(())
    }
}

fn source_error(cancel: &AtomicBool) -> ToolError {
    check_cancel(cancel).err().unwrap_or_else(|| ToolError::new(
        "blind_listening.source_unavailable",
        "Both sources must be intact retained audio in this conversation. Use native references from exact complete renders or audio_reference_attach.",
    ))
}

fn match_error(status: ListeningMatch) -> ToolError {
    match status {
        ListeningMatch::Unmeasured => ToolError::new(
            "blind_listening.unmeasurable",
            "Both delivered excerpts need measurable loudness. Choose audible passages and available channels.",
        ),
        _ => ToolError::new(
            "blind_listening.unmatched",
            "Playback loudness could not be matched for both excerpts.",
        ),
    }
}

impl Store {
    fn blind_scope(&self, session: &str, authority: Authority<'_>) -> Result<Scope, ToolError> {
        let (dir, meta) = self.find(session).map_err(|_| unavailable())?;
        if let Authority::Panel(incarnation) = authority {
            super::super::session_usage::verify_at(&dir, Some(incarnation))
                .map_err(|_| unavailable())?;
        }
        Ok(Scope {
            root: self.root.clone(),
            session_dir: dir,
            project: meta.project_path,
            owner: authority.owner(),
        })
    }

    pub(crate) fn blind_listening(
        &self,
        session: &str,
        authority: Authority<'_>,
        command: BlindCommand,
        stop: &AtomicBool,
    ) -> Result<Value, ToolError> {
        check_cancel(stop)?;
        let scope = self.blind_scope(session, authority)?;
        match command {
            BlindCommand::Prepare(args) => prepare(self, session, authority, scope, args, stop),
            BlindCommand::Replay { pair_id } => {
                replay(self, session, authority, &scope, &pair_id, stop)
            }
            BlindCommand::Judge {
                pair_id,
                preference,
            } => judge(self, session, authority, &scope, &pair_id, preference, stop),
        }
    }
}

fn prepare(
    store: &Store,
    session: &str,
    authority: Authority<'_>,
    scope: Scope,
    args: BlindPrepare,
    stop: &AtomicBool,
) -> Result<Value, ToolError> {
    let window = ComparisonWindow {
        duration: args.duration,
        reference_start: args.reference_start.unwrap_or_default(),
        candidate_start: args.candidate_start.unwrap_or_default(),
    };
    let rate = args
        .clip_sample_rate
        .unwrap_or(crate::ai::catalog::AudioInput::DEFAULT_SAMPLE_RATE);
    if !(0.4..=commands::PAIR_MAX_SECONDS).contains(&window.duration)
        || [window.reference_start, window.candidate_start]
            .iter()
            .any(|start| !start.is_finite() || *start < 0.0)
        || !(8_000..=48_000).contains(&rate)
    {
        return Err(ToolError::new(
            "blind_listening.arguments",
            "Choose finite nonnegative starts, a duration of 0.4 to 8 seconds, and a delivery rate of 8000 to 48000 Hz.",
        ));
    }
    let (channel, selection) = match args.channel.unwrap_or(BlindChannel::Mono) {
        BlindChannel::Mono => (AuditionChannel::Mono, "mono"),
        BlindChannel::Left => (AuditionChannel::Left, "left"),
        BlindChannel::Right => (AuditionChannel::Right, "right"),
        BlindChannel::Stereo => (AuditionChannel::Stereo, "stereo"),
    };
    let left = Source::open(store, session, &args.reference, stop)?;
    let right = Source::open(store, session, &args.candidate, stop)?;
    let stopped = || stop.load(Ordering::Acquire);
    let cancel = ComparisonCancellation::new(&stopped);
    let clone = |source: &Source| {
        source
            .file
            .handle()
            .try_clone()
            .map_err(|_| source_error(stop))
    };
    let pair = read_open_listening_pair_cancellable(
        OpenedComparisonSource { path: &left.path, file: clone(&left)? },
        OpenedComparisonSource { path: &right.path, file: clone(&right)? },
        window,
        cancel,
    ).map_err(|_| check_cancel(stop).err().unwrap_or_else(|| ToolError::new(
        "blind_listening.window", "Could not read the complete requested passage from both retained sources. Check the source intervals and try a shorter window.",
    )))?;
    let audio = commands::listening_pair_cancellable(
        &pair.reference.buffer,
        &pair.candidate.buffer,
        channel,
        rate,
        cancel,
    )
    .map_err(|_| {
        check_cancel(stop)
            .err()
            .unwrap_or_else(|| match_error(ListeningMatch::Unmeasured))
    })?;
    if audio.status != ListeningMatch::Matched {
        return Err(match_error(audio.status));
    }
    let (Some(left_lufs), Some(right_lufs)) = (audio.reference_lufs, audio.candidate_lufs) else {
        return Err(match_error(ListeningMatch::Unmeasured));
    };

    let mut random = [0u8; 33];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| unavailable())?;
    let id = oc_market::verify::hex(&random[..32]);
    let reverse = random[32] & 1 != 0;
    let playback = |clip: &commands::AuditionAudio, gain_db, measured_lufs| {
        let wave = base64::engine::general_purpose::STANDARD
            .decode(&clip.base64)
            .map_err(|_| unavailable())?;
        Ok::<_, ToolError>(PlaybackEvidence {
            delivered_sha256: format!("{:x}", Sha256::digest(wave)),
            gain_db,
            measured_lufs,
        })
    };
    let left_playback = playback(&audio.reference_audio, audio.reference_gain_db, left_lufs)?;
    let right_playback = playback(&audio.candidate_audio, audio.candidate_gain_db, right_lufs)?;
    // Archive eviction and grant retirement use the same store lock. Reserve
    // both raw files only after the pair has passed generation and validation.
    let archive_lock = store.mutation_lock().map_err(|_| unavailable())?;
    if store.blind_scope(session, authority)? != scope {
        return Err(unavailable());
    }
    left.check_grant(store, session, &args.reference, stop)?;
    right.check_grant(store, session, &args.candidate, stop)?;
    let mut paths: HashSet<_> = native_audio::pinned_tokens(&scope.root, None)
        .iter()
        .map(|token| audition_archive::render_dir(&scope.root).join(format!("{token}.wav")))
        .collect();
    paths.extend(
        lock_pairs()
            .iter()
            .filter(|pair| pair.scope.root == scope.root && pair.scope != scope)
            .flat_map(|pair| pair.takes.iter().map(|take| take.private_path.clone())),
    );
    paths.extend([left.path.clone(), right.path.clone()]);
    if audition_archive::pinned_bytes(&paths) > PIN_BUDGET {
        return Err(ToolError::new(
            "blind_listening.archive_budget",
            "Both raw sources could not be held within the conversation audio archive budget.",
        ));
    }

    let delivered = Delivered {
        sample_rate: rate,
        channels: channel.channels(),
        frames: audio.frames,
        nyquist_hz: f64::from(rate) / 2.0,
        encoding: "pcm_s16le",
        channel_selection: selection,
    };
    let mut takes = [
        left.take(
            "reference",
            args.reference,
            &pair.reference,
            &delivered,
            left_playback,
        ),
        right.take(
            "candidate",
            args.candidate,
            &pair.candidate,
            &delivered,
            right_playback,
        ),
    ];
    let mut clips = [audio.reference_audio, audio.candidate_audio];
    if reverse {
        takes.swap(0, 1);
        clips.swap(0, 1);
    }
    let mut pairs = lock_pairs();
    if pairs.iter().any(|pair| pair.id == id)
        || pairs.iter().filter(|pair| pair.scope != scope).count() >= MAX_PAIRS
    {
        return Err(unavailable());
    }
    check_cancel(stop)?;
    pairs.retain(|pair| pair.scope != scope);
    let pending = Pending {
        expires: Instant::now() + TTL,
        scope,
        id,
        takes,
        delivered,
        clips: Arc::new(clips),
    };
    pairs.push(pending.clone());
    drop(pairs);
    drop(archive_lock);
    Ok(pending.playback())
}

fn with_pending<T>(
    store: &Store,
    session: &str,
    authority: Authority<'_>,
    scope: &Scope,
    id: &str,
    stop: &AtomicBool,
    use_pair: impl FnOnce(&mut Vec<Pending>, usize) -> T,
) -> Result<T, ToolError> {
    let find = |pair: &Pending| pair.scope == *scope && pair.id == id;
    let pending = lock_pairs()
        .iter()
        .find(|pair| find(pair))
        .cloned()
        .ok_or_else(unavailable)?;
    let verify = |take: &Take| {
        let source = Source::open(store, session, &take.source_reference, stop)?;
        if (source.sha256.as_str(), source.path.as_path())
            != (take.source_sha256.as_str(), take.private_path.as_path())
        {
            return Err(source_error(stop));
        }
        Ok(source)
    };
    let verified = pending
        .takes
        .iter()
        .map(verify)
        .collect::<Result<Vec<_>, _>>()?;
    let _lock = store.mutation_lock().map_err(|_| unavailable())?;
    if store.blind_scope(session, authority)? != *scope {
        return Err(unavailable());
    }
    for (source, take) in verified.iter().zip(&pending.takes) {
        source.check_grant(store, session, &take.source_reference, stop)?;
    }
    let mut pairs = lock_pairs();
    let index = pairs.iter().position(find).ok_or_else(unavailable)?;
    Ok(use_pair(&mut pairs, index))
}

fn replay(
    store: &Store,
    session: &str,
    authority: Authority<'_>,
    scope: &Scope,
    id: &str,
    stop: &AtomicBool,
) -> Result<Value, ToolError> {
    let pair = with_pending(
        store,
        session,
        authority,
        scope,
        id,
        stop,
        |pairs, index| pairs[index].clone(),
    )?;
    Ok(pair.playback())
}

fn judge(
    store: &Store,
    session: &str,
    authority: Authority<'_>,
    scope: &Scope,
    id: &str,
    preference: BlindPreference,
    stop: &AtomicBool,
) -> Result<Value, ToolError> {
    let pair = with_pending(store, session, authority, scope, id, stop, Vec::remove)?;
    let [a, b] = pair.takes;
    Ok(json!({"blind": {
        "status": "revealed", "pair_id": id, "preference": preference,
        "delivered_format": pair.delivered, "a": a, "b": b,
        "processing": {"gain": "static_attenuation", "alignment_shift_frames": 0,
            "stretch": false, "limiter": false, "loudness": "integrated_lufs_on_delivered_pcm",
            "provider_processing": "unknown"},
    }}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::audio_analysis::decode_blind;

    #[test]
    fn blind_comparison_releases_expired_pins_and_refuses_other_owners() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let store = Store::new(workspace.join("sessions"));
        let session = store
            .create(None, None, Some("Listening"), None)
            .unwrap()
            .id;
        let reference = |name: &str, hz: f32| {
            let mono: Vec<_> = (0..48_000)
                .map(|frame| 0.25 * (std::f32::consts::TAU * hz * frame as f32 / 48_000.0).sin())
                .collect();
            std::fs::write(
                workspace.join(name),
                oc_engine::wav::mono_wav_bytes(&mono, 48_000).unwrap(),
            )
            .unwrap();
            store
                .attach_reference_audio(&session, &workspace, name)
                .unwrap()["source_render"]
                .clone()
        };
        let args = json!({"blind":{"op":"prepare","reference":reference("a.wav", 220.0),
            "candidate":reference("b.wav", 330.0),"duration":0.75}});
        let cancel = AtomicBool::new(true);
        let invoke = |authority, args: &Value| {
            store.blind_listening(&session, authority, decode_blind(args).unwrap(), &cancel)
        };
        let owner = Authority::Terminal("host-1");
        assert_eq!(
            invoke(owner, &args).unwrap_err().kind(),
            Some("blind_listening.cancelled")
        );
        assert!(pinned_paths(store.root(), None).is_empty());
        cancel.store(false, Ordering::Release);
        let pair = invoke(owner, &args).unwrap();
        let pair_id = pair["blind"]["pair_id"].as_str().unwrap();
        let replay = json!({"blind":{"op":"replay","pair_id":pair_id}});
        assert_eq!(pinned_paths(store.root(), None).len(), 2);
        assert_eq!(
            invoke(Authority::Terminal("host-2"), &replay)
                .unwrap_err()
                .kind(),
            Some("blind_listening.unavailable")
        );
        lock_pairs()
            .iter_mut()
            .find(|pair| pair.id == pair_id)
            .unwrap()
            .expires = Instant::now();
        assert_eq!(
            invoke(owner, &replay).unwrap_err().kind(),
            Some("blind_listening.unavailable")
        );
        assert!(pinned_paths(store.root(), None).is_empty());
    }
}
