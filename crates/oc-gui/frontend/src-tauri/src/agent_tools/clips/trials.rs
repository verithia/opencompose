//! One bounded A/B trial belongs to an admitted conversation and live base.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use oc_engine::render_cancel::CancelToken;
use serde_json::{Value, json};

use super::{ClipInput, CommitMode, DocumentBase, targets};
use crate::{
    ai::agent_loop::{Dispatched, ReviewedWrite},
    commands::{
        DocumentBase as PublicationBase,
        clip_local::{DeclarationChange, check_batch_base},
        clip_reply::ScopedClipEdit,
        render::{
            AuditionChannel,
            trial::{self, Media, Passage},
        },
        shared::ProjectMedia,
    },
    state::{
        AppState, AppStateInner,
        clip_document::{Candidate, Issue},
    },
    tool_registry::{
        ToolId,
        arguments::{
            MAX_BATCH_OPERATIONS, ProjectRevision, ToolArguments, typed_arguments,
            within_write_budget,
        },
    },
};

const LIFETIME: Duration = Duration::from_secs(600);
const MAX_SOURCE_BYTES: usize = 512 * 1024;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Choice {
    A,
    B,
}

fn choice_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Choice as schemars::JsonSchema>::json_schema(generator)
}

impl Choice {
    fn index(&self) -> usize {
        match self {
            Self::A => 0,
            Self::B => 1,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

typed_arguments! {
    #[serde(deny_unknown_fields)]
    pub(crate) struct PrepareArgs => TrialPrepare {
        /// The exact base object from project_get.
        base: DocumentBase,
        /// Declaration changes for candidate a, using edit's batch operations.
        #[schemars(length(min = 1, max = 15))]
        a: Vec<DeclarationChange>,
        /// Declaration changes for candidate b. Both arrays together can contain at most 16 operations.
        #[schemars(length(min = 1, max = 15))]
        b: Vec<DeclarationChange>,
    }
    #[serde(deny_unknown_fields)]
    pub(crate) struct CompareArgs => TrialCompare {
        #[schemars(length(min = 1, max = 128))]
        trial_id: String,
        /// Inclusive start in project seconds.
        #[schemars(range(min = 0.0, max = 120.0))]
        start: f64,
        /// Exclusive end in project seconds. The window can span up to eight seconds.
        #[schemars(range(min = 0.0, max = 120.0))]
        end: f64,
        /// Defaults to master. Also accepts track(name), bus(name), or detector(bus(name).fx1.sidechain1).
        #[schemars(length(min = 1, max = 256))]
        tap: Option<String>,
        /// Listening excerpt channel. Defaults to stereo.
        channel: Option<String>,
        /// Listening excerpt rate, independent of the native comparison. Defaults to 24000 Hz.
        #[schemars(range(min = 8000, max = 48000))]
        clip_sample_rate: Option<u32>,
    }
    #[serde(deny_unknown_fields)]
    pub(crate) struct AdoptArgs => TrialAdopt {
        #[schemars(length(min = 1, max = 128))]
        trial_id: String,
        #[schemars(schema_with = "choice_schema")]
        candidate: Choice,
        expected_revision: ProjectRevision,
    }
    #[serde(deny_unknown_fields)]
    pub(crate) struct DiscardArgs => TrialDiscard {
        #[schemars(length(min = 1, max = 128))]
        trial_id: String,
    }
}

#[derive(Default)]
pub(crate) struct Trials(Option<Trial>);

struct Trial {
    id: String,
    owner: String,
    expires: Instant,
    base: PublicationBase,
    rate: u32,
    candidates: [Candidate; 2],
    media: Media,
    compared: bool,
}

fn stale() -> Issue {
    Issue::refusal(
        "trial.stale",
        "The trial parent, render rate or workspace changed. Prepare a fresh trial.",
    )
}

fn missing() -> Issue {
    Issue::refusal(
        "trial.unavailable",
        "This trial is unavailable in the current conversation.",
    )
}

fn expired() -> Issue {
    Issue::refusal(
        "trial.expired",
        "This trial expired. Prepare a fresh trial.",
    )
}

impl Trials {
    fn get(&mut self, owner: &str, id: &str, now: Instant) -> Result<&mut Trial, Issue> {
        let trial = self.0.as_ref().ok_or_else(missing)?;
        let owned = trial.owner == owner && trial.id == id;
        if now >= trial.expires {
            self.0 = None;
            return Err(if owned { expired() } else { missing() });
        }
        if !owned {
            return Err(missing());
        }
        Ok(self.0.as_mut().unwrap())
    }
}

fn rate(inner: &AppStateInner) -> u32 {
    inner
        .project
        .properties
        .export
        .and_then(|export| export.sample_rate)
        .unwrap_or(inner.audio.sample_rate)
}

fn check_active(inner: &AppStateInner, caller: &str, adopting: bool) -> Result<(), Issue> {
    if inner.authored.is_none() {
        return Err(Issue::refusal(
            "clip.workspace",
            "Open a clip project first.",
        ));
    }
    if inner.previewing()
        || inner.discard_pending
        || inner.exit_ready
        || inner.undo.is_in_gesture()
        || inner.audio.recorder.recording()
        || inner.audio.midi_recorder.recording()
        || inner.transaction.as_ref().is_some_and(|txn| {
            !adopting
                || !(crate::state::terminal_caller(caller)
                    || crate::state::loop_batch_owner(caller))
                || txn.owner != caller
                || inner.clip_batch_edited()
        })
    {
        return Err(Issue::refusal(
            "trial.busy",
            "Finish the active document operation before using the trial.",
        ));
    }
    Ok(())
}

impl Trial {
    fn check(&self, inner: &AppStateInner, caller: &str, adopting: bool) -> Result<(), Issue> {
        if Instant::now() >= self.expires {
            return Err(expired());
        }
        if PublicationBase::capture(inner) != self.base || rate(inner) != self.rate {
            return Err(stale());
        }
        check_active(inner, caller, adopting)
    }
}

fn stage(
    input: &ClipInput,
    changes: &[DeclarationChange],
    media: &ProjectMedia,
) -> Result<Candidate, Issue> {
    use DeclarationChange::*;
    if changes.iter().any(|change| {
        matches!(
            change,
            CopyPreset { .. } | MakePresetUnique { .. } | Consolidate { .. } | Bounce { .. }
        )
    }) {
        return Err(Issue::refusal(
            "trial.edit",
            "Trials use declaration changes that do not import, copy a preset, consolidate, or bounce.",
        ));
    }
    check_batch_base(
        changes,
        &input.document,
        &input.source,
        (
            input.stamp.document_start,
            input.stamp.revision,
            input.stamp.epoch,
        ),
        false,
        |selector, stamp, expected, insert, stale| {
            targets::check_declaration_base(
                &input.document,
                &input.source,
                selector,
                stamp,
                expected,
                insert,
                stale,
            )
        },
    )?;
    let candidate = targets::declarations(&input.document, &input.source, changes, Some(media))?
        .candidate
        .ok_or_else(|| {
            Issue::refusal(
                "trial.no_change",
                "Each candidate must make a source change.",
            )
        })?;
    if candidate.source.as_bytes() == input.source.as_bytes() {
        return Err(Issue::refusal(
            "trial.no_change",
            "Each candidate must make a source change.",
        ));
    }
    if candidate.source.len() > MAX_SOURCE_BYTES {
        return Err(Issue::refusal(
            "trial.budget",
            "Each trial candidate may contain at most 512 KiB of source.",
        ));
    }
    Ok(candidate)
}

fn prepare(
    state: &AppState,
    caller: &str,
    owner: String,
    trials: &mut Trials,
    args: PrepareArgs,
    cancel: &CancelToken,
) -> Result<Value, Issue> {
    if args.a.is_empty() || args.b.is_empty() || args.a.len() + args.b.len() > MAX_BATCH_OPERATIONS
    {
        return Err(Issue::refusal(
            "trial.arguments",
            "Pass two nonempty arrays with up to 16 changes in total.",
        ));
    }
    let (input, base, rate, media) = {
        let inner = state.lock_inner();
        check_active(&inner, caller, false)?;
        let input = ClipInput::capture(&inner).ok_or_else(stale)?;
        let base = PublicationBase::capture(&inner);
        if trials
            .0
            .as_ref()
            .is_some_and(|t| Instant::now() >= t.expires || t.base != base)
        {
            trials.0 = None;
        }
        if trials.0.as_ref().is_some_and(|t| t.owner != owner) {
            return Err(Issue::refusal(
                "trial.busy",
                "The current project already has an active trial.",
            ));
        }
        (input, base, rate(&inner), ProjectMedia::capture(&inner))
    };
    if input.source.len() > MAX_SOURCE_BYTES {
        return Err(Issue::refusal(
            "trial.budget",
            "The trial parent may contain at most 512 KiB of source.",
        ));
    }
    if input.staged_base().as_ref() != Some(&args.base) {
        return Err(stale());
    }
    trial::check_rate(rate)?;
    let mut paths = trial::paths(&input.document, rate)?;
    trial::check_cancel(cancel)?;
    let a = stage(&input, &args.a, &media)?;
    trial::check_cancel(cancel)?;
    let b = stage(&input, &args.b, &media)?;
    if a.source == b.source {
        return Err(Issue::refusal(
            "trial.no_change",
            "The two candidates must differ.",
        ));
    }
    paths.extend(trial::paths(&a.document, rate)?);
    paths.extend(trial::paths(&b.document, rate)?);
    let media_proof = Media::capture(&media, paths, cancel)?;
    let inner = state.lock_inner();
    check_active(&inner, caller, false)?;
    input.check_publication(&inner)?;
    if PublicationBase::capture(&inner) != base || rate != self::rate(&inner) {
        return Err(stale());
    }
    trial::check_cancel(cancel)?;
    let id = crate::autosave::new_session_id();
    let expires = Instant::now() + LIFETIME;
    trials.0 = Some(Trial {
        id: id.clone(),
        owner,
        expires,
        base,
        rate,
        candidates: [a, b],
        media: media_proof,
        compared: false,
    });
    Ok(
        json!({"ok":true,"trial_id":id,"base":args.base,"candidates":["a","b"],"expires_in_s":LIFETIME.as_secs()}),
    )
}

fn compare(
    state: &AppState,
    caller: &str,
    trial: &mut Trial,
    args: CompareArgs,
    cancel: &CancelToken,
) -> Result<Value, Issue> {
    // An unsuccessful re-comparison invalidates the earlier listening result.
    trial.compared = false;
    if args
        .tap
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > 256)
    {
        return Err(Issue::refusal(
            "trial.tap",
            "Choose a tap selector up to 256 bytes.",
        ));
    }
    let channel = AuditionChannel::parse(args.channel.as_deref().unwrap_or("stereo"))
        .map_err(|e| Issue::refusal("trial.arguments", e))?;
    let clip_sample_rate = args.clip_sample_rate.unwrap_or(24_000);
    if !(8_000..=48_000).contains(&clip_sample_rate) {
        return Err(Issue::refusal(
            "trial.arguments",
            "Choose a listening rate from 8000 to 48000 Hz.",
        ));
    }
    let (parent, media) = {
        let inner = state.lock_inner();
        trial.check(&inner, caller, false)?;
        (
            inner.authored.clone().ok_or_else(stale)?,
            ProjectMedia::capture(&inner),
        )
    };
    let mut result = trial::compare(
        &parent,
        [&trial.candidates[0].document, &trial.candidates[1].document],
        Passage {
            start: args.start,
            end: args.end,
            tap: args.tap.as_deref(),
            sample_rate: trial.rate,
            listen_channel: channel,
            listen_rate: clip_sample_rate,
        },
        &trial.media,
        &media,
        cancel,
    )?;
    let inner = state.lock_inner();
    trial.check(&inner, caller, false)?;
    trial::check_cancel(cancel)?;
    trial.compared = true;
    result["ok"] = json!(true);
    result["trial_id"] = json!(trial.id);
    Ok(result)
}

fn adopt(
    state: &AppState,
    caller: &str,
    trial: &mut Trial,
    args: AdoptArgs,
    attach_changes: bool,
    cancel: &CancelToken,
) -> Result<Dispatched, Issue> {
    let (input, media) = {
        let inner = state.lock_inner();
        trial.check(&inner, caller, true)?;
        if inner.revision != args.expected_revision.0 {
            return Err(stale());
        }
        if !trial.compared {
            return Err(Issue::refusal(
                "trial.compare_required",
                "Compare the two candidates before adopting one.",
            ));
        }
        (
            ClipInput::capture(&inner).ok_or_else(stale)?,
            ProjectMedia::capture(&inner),
        )
    };
    if let Err(error) = trial.media.verify(&media, cancel) {
        trial.compared = false;
        return Err(error);
    }
    let mut inner = state.lock_inner();
    trial.check(&inner, caller, true)?;
    input.check_publication(&inner)?;
    if let Err(error) = trial.media.check_stamps(&media) {
        trial.compared = false;
        return Err(error);
    }
    trial::check_cancel(cancel)?;
    let next = trial.candidates[args.candidate.index()].clone();
    let warnings = super::WarningPage::issues(&next.warnings, 0);
    let previous = input
        .commit(&mut inner, next, caller, CommitMode::Structured)?
        .ok_or_else(stale)?;
    let mut receipt = super::MutationReceipt::of(&inner);
    receipt.publish = inner.transaction.is_none();
    receipt.warnings = warnings;
    let mut result = json!(receipt);
    result["trial_id"] = json!(trial.id);
    result["candidate"] = json!(args.candidate.name());
    trial.compared = false;
    Ok(Dispatched {
        value: result,
        changes: attach_changes
            .then(|| super::clip_changes(&inner, &previous))
            .flatten(),
        written: attach_changes
            .then(|| ReviewedWrite::capture(&inner, caller, &previous.source))
            .flatten(),
        clip_edit: ScopedClipEdit::capture(trial.base, previous, &inner),
    })
}

pub(crate) fn dispatch(
    state: &AppState,
    id: ToolId,
    args: &Value,
    caller: &str,
    attach_changes: bool,
    cancel: Arc<AtomicBool>,
) -> Result<Dispatched, Issue> {
    let owner = crate::state::caller_conversation(caller).ok_or_else(|| {
        Issue::refusal(
            "trial.conversation",
            "Bind a saved conversation before using a project trial.",
        )
    })?;
    let owner = format!("{}:{owner}", caller.split(':').next().unwrap_or_default());
    let invalid = |error: crate::tool_registry::arguments::ArgumentError| {
        Issue::refusal("trial.arguments", error.to_string())
    };
    let mut trials = state
        .trials
        .try_lock()
        .map_err(|_| Issue::refusal("trial.busy", "Another trial operation is running."))?;
    let token = CancelToken::from_flag(Arc::clone(&cancel));
    trial::check_cancel(&token)?;
    match id {
        ToolId::TrialPrepare => {
            if !within_write_budget([args]) {
                return Err(Issue::refusal(
                    "trial.budget",
                    "Trial arguments may contain at most 1 MiB.",
                ));
            }
            let args = PrepareArgs::decode(args).map_err(invalid)?;
            prepare(state, caller, owner, &mut trials, args, &token).map(Dispatched::from)
        }
        ToolId::TrialCompare => {
            let args = CompareArgs::decode(args).map_err(invalid)?;
            let trial = trials.get(&owner, &args.trial_id, Instant::now())?;
            let job = state
                .native_jobs
                .register(cancel)
                .map_err(|message| Issue::refusal("trial.busy", message))?;
            compare(state, caller, trial, args, &job.cancel_token()).map(Dispatched::from)
        }
        ToolId::TrialAdopt => {
            let args = AdoptArgs::decode(args).map_err(invalid)?;
            let trial = trials.get(&owner, &args.trial_id, Instant::now())?;
            let result = adopt(state, caller, trial, args, attach_changes, &token)?;
            trials.0 = None;
            Ok(result)
        }
        ToolId::TrialDiscard => {
            let args = DiscardArgs::decode(args).map_err(invalid)?;
            trials.get(&owner, &args.trial_id, Instant::now())?;
            trials.0 = None;
            Ok(json!({"ok":true,"trial_id":args.trial_id,"discarded":true}).into())
        }
        _ => unreachable!("trial dispatch requires a trial tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_releases_both_candidates_and_other_conversations_cannot_use_the_id() {
        let state = AppState::new();
        let inner = state.lock_inner();
        let a = Candidate::parse("@project \"A\"\n@track Keys\n".into()).unwrap();
        let b = Candidate::parse("@project \"B\"\n@track Keys\n".into()).unwrap();
        let now = Instant::now();
        let media = Media::capture(
            &ProjectMedia::capture(&inner),
            Default::default(),
            &CancelToken::default(),
        )
        .unwrap();
        let mut trials = Trials(Some(Trial {
            id: "id".into(),
            owner: "terminal:owner".into(),
            expires: now + LIFETIME,
            base: PublicationBase::capture(&inner),
            rate: 48_000,
            candidates: [a, b],
            media,
            compared: true,
        }));
        assert_eq!(
            trials
                .get("terminal:another", "id", now)
                .err()
                .unwrap()
                .code,
            "trial.unavailable"
        );
        assert!(trials.get("terminal:owner", "id", now).is_ok());
        assert_eq!(
            trials
                .get("terminal:owner", "id", now + LIFETIME)
                .err()
                .unwrap()
                .code,
            "trial.expired"
        );
        assert!(trials.0.is_none());
    }
}
