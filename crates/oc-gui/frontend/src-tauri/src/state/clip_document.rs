//! A clip workspace owns its source and identities. Only a checked, disposable
//! playback projection reaches the engine. History pairs authored changes
//! with exact source changes so reopening keeps session identities.
use super::{AppStateInner, UndoEdit};
use crate::commands::DocumentBase;
use oc_dsl::{
    ast,
    authored::{
        self, SessionProof,
        lowering::{Checked, LowerError, ScoreDelta},
        validation::{Capabilities, Finding, Severity},
    },
    source_map::{ByteSpan, SourceLimits},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

mod delta;
mod history;
mod local;
pub(crate) mod placement;
pub(crate) mod splice;
pub(crate) use delta::{MAX_TEXT_EDITS, same_clip, same_placement, same_position, source_edits};
#[cfg(test)]
use history::apply_history;
pub(super) use history::checkpoints::Checkpoints;
use history::decode;
pub(super) use history::{
    entry_changes, journal_head, protect_clip_branch, recoverable_branch_head, typed_head,
    window_patch,
};
pub(crate) use local::{ClipSession, EditSource};
pub(crate) use splice::SourcePatch;

pub(crate) const SCORE_ONLY: &str =
    "This operation edits a score. Use a clip document edit instead.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipDocument {
    pub project: authored::Project,
    /// Available when the typed editor already wrote the complete canonical text.
    /// A wire projection or a plain source read has no such receipt.
    #[serde(skip)]
    pub(crate) canonical_digest: Option<[u8; 32]>,
    /// Built on the first inspection, never on the edit path.
    #[serde(skip)]
    pub(crate) inspection_targets: std::sync::OnceLock<crate::agent_tools::clips::TargetIndex>,
    /// None means the engine can attempt preparation. Resource loading and
    /// rendering are separate checks and can still fail.
    pub playback_gap: Option<PlaybackGap>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dormant_hosted_automation: Vec<authored::ClipId>,
    /// The identity walk from preparation, reused by the next edit while it
    /// still covers the project's declarations.
    #[serde(skip)]
    pub(crate) session: Option<ClipSession>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RouteFactsStamp {
    base: DocumentBase,
    sample_rate: u32,
}

impl RouteFactsStamp {
    pub(crate) fn capture(inner: &AppStateInner) -> Self {
        Self {
            base: DocumentBase::capture(inner),
            sample_rate: inner.audio.sample_rate,
        }
    }

    pub(crate) fn publish(
        self,
        inner: &mut AppStateInner,
        sample_rate: u32,
        capabilities: &Arc<Capabilities>,
    ) {
        if self.sample_rate == sample_rate
            && self == Self::capture(inner)
            && !capabilities.native_outputs.is_empty()
        {
            inner.route_facts = Some(PreparedRouteFacts {
                stamp: self,
                capabilities: Arc::clone(capabilities),
            });
        }
    }
}

/// Host facts live outside the document and history. Keep one receipt from
/// explicit native preparation for the current document and device rate.
pub(crate) struct PreparedRouteFacts {
    stamp: RouteFactsStamp,
    capabilities: Arc<Capabilities>,
}

impl PreparedRouteFacts {
    fn for_current(inner: &AppStateInner, stamp: RouteFactsStamp) -> Option<&Arc<Capabilities>> {
        inner
            .route_facts
            .as_ref()
            .filter(|facts| facts.stamp == stamp)
            .map(|facts| &facts.capabilities)
    }
}

/// Capture the routing authority even when preparation has yet to supply facts.
#[derive(Clone)]
pub(crate) struct RouteFactsRead {
    stamp: RouteFactsStamp,
    capabilities: Option<Arc<Capabilities>>,
}

impl RouteFactsRead {
    pub(crate) fn capture(inner: &AppStateInner) -> Self {
        let stamp = RouteFactsStamp::capture(inner);
        Self {
            stamp,
            capabilities: PreparedRouteFacts::for_current(inner, stamp).cloned(),
        }
    }

    pub(crate) fn capabilities(&self) -> &Capabilities {
        static UNKNOWN: LazyLock<Capabilities> = LazyLock::new(Capabilities::default);
        self.capabilities.as_deref().unwrap_or(&UNKNOWN)
    }

    pub(crate) fn check(&self, inner: &AppStateInner) -> Result<(), Issue> {
        let stamp = RouteFactsStamp::capture(inner);
        let same_facts = match (
            &self.capabilities,
            PreparedRouteFacts::for_current(inner, stamp),
        ) {
            (Some(before), Some(now)) => Arc::ptr_eq(before, now),
            (None, None) => true,
            _ => false,
        };
        if self.stamp != stamp || !same_facts {
            return Err(Issue::refusal(
                "clip.route_facts_stale",
                "The routing information changed. Open the route picker again.",
            ));
        }
        Ok(())
    }
}

/// File fingerprint from the current installation or a successful publication.
/// The journal head and recovery files can both contain unsaved edits.
#[derive(Default)]
pub(crate) struct SavedClip {
    file: Option<(PathBuf, String)>,
    // Independent of session IDs. Compare this cheap root only for snapshots
    // whose source was verified at installation or save.
    source_key: Option<[u8; 32]>,
    pending: usize,
    overlapped: bool,
}

impl SavedClip {
    pub(crate) fn replace(&mut self, file: Option<(PathBuf, String)>) {
        if self.pending != 0 {
            self.overlapped = true;
        }
        self.file = file;
        self.source_key = None;
    }

    pub(crate) fn record(&mut self, file: Option<(PathBuf, String)>, key: Option<[u8; 32]>) {
        self.replace(file);
        self.source_key = key;
    }

    pub(crate) fn renamed(&mut self, from: &Path, to: &Path, digest: Option<&str>) {
        // A same-directory rename moves the saved file, not any later edits.
        let prior = self
            .file
            .take()
            .filter(|(path, hash)| path == from && Some(hash.as_str()) == digest);
        self.record(
            prior.map(|(_, hash)| (to.to_owned(), hash)),
            self.source_key,
        );
    }

    // The exit writer releases the document mutex around disk I/O. A save,
    // open or second writer can win in either order. Never use completion
    // order as evidence of which bytes ultimately reached the file.
    pub(crate) fn start_write(&mut self) {
        self.overlapped = self.pending != 0;
        self.pending += 1;
    }

    pub(crate) fn finish_write(&mut self, file: Option<(PathBuf, String)>) {
        self.finish_snapshot(file, None);
    }

    pub(crate) fn finish_snapshot(
        &mut self,
        file: Option<(PathBuf, String)>,
        key: Option<[u8; 32]>,
    ) {
        self.pending -= 1;
        if self.overlapped {
            self.file = None;
        } else if file.is_some() {
            self.file = file;
            self.source_key = key;
        }
    }

    fn matches(&self, path: Option<&Path>, text: &str, key: Option<[u8; 32]>) -> bool {
        let Some((saved, hash)) = &self.file else {
            return false;
        };
        // Only returning to the saved content can require a disk read.
        // A missing, redirected or externally replaced file is not evidence
        // that it is safe to close the restored document without saving.
        self.pending == 0
            && Some(saved.as_path()) == path
            && self.source_key.zip(key).map_or_else(
                || {
                    crate::project_data::content_sha256_bytes(text.as_bytes()).as_ref()
                        == Some(hash)
                },
                |(a, b)| a == b,
            )
            && saved
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == text.len() as u64)
            && crate::project_data::content_sha256(saved).as_ref() == Some(hash)
    }
}

impl ClipDocument {
    // A mismatch rules out a formatting-only edit without writing both
    // documents under the workspace lock. A match never establishes equality.
    fn same_content(&self, other: &Self) -> bool {
        if let (Some(previous), Some(next)) = (&self.session, &other.session)
            && next.changed_from(previous)
        {
            return false;
        }
        if let (Some(a), Some(b)) = (self.canonical_digest, other.canonical_digest) {
            if a != b {
                return false;
            }
            // Float equality alone cannot distinguish signed zeros in an
            // edited source. Use the fast path only with both writer stamps.
            if self.project.same_declarations(&other.project) {
                return true;
            }
        }
        authored::serialize(&self.project) == authored::serialize(&other.project)
    }

    pub(crate) fn inspection_targets(&self) -> &crate::agent_tools::clips::TargetIndex {
        self.inspection_targets
            .get_or_init(|| crate::agent_tools::clips::TargetIndex::new(&self.project))
    }

    /// Resolve the UI's media reference against the authored score, even when
    /// a different feature has prevented this document from being lowered.
    pub(crate) fn references_sample(&self, file: &str) -> bool {
        self.project.definitions().any(|clip| {
            matches!(&clip.content, authored::ClipContent::Sample(source) if source.sample == file)
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlaybackGap {
    pub code: String,
    pub owner: Option<String>,
    pub form: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Issue {
    pub code: &'static str,
    pub message: String,
    pub span: Option<ByteSpan>,
    pub related: Box<[ByteSpan]>,
    pub owner: Option<String>,
    pub hint: Box<str>,
}

impl Issue {
    fn located(mut self, source: &str) -> Self {
        if let Some(prefix) = self.span.and_then(|span| source.get(..span.start())) {
            let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            let column = prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count()
                + 1;
            self.message = format!("Line {line}, column {column} — {}", self.message);
        }
        self
    }

    pub fn refusal(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            span: None,
            related: Box::default(),
            owner: None,
            hint: Box::default(),
        }
    }
}
impl From<authored::Diagnostic> for Issue {
    fn from(value: authored::Diagnostic) -> Self {
        Self {
            code: value.code(),
            message: value.kind.to_string(),
            span: Some(value.span),
            related: Box::default(),
            owner: None,
            hint: value.hint().into(),
        }
    }
}
impl From<authored::ops::EditError> for Issue {
    fn from(error: authored::ops::EditError) -> Self {
        match error {
            authored::ops::EditError::Validation(f) => Self::from(*f),
            authored::ops::EditError::Source(d) => Self::from(*d),
            other => Self::refusal("clip.operation", other.to_string()),
        }
    }
}

impl From<Finding> for Issue {
    fn from(value: Finding) -> Self {
        Self {
            code: value.code(),
            message: value.to_string(),
            hint: value.hint().into(),
            span: value.span,
            related: value.related.into(),
            owner: Some(value.owner),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Candidate {
    pub document: ClipDocument,
    pub score: ast::Project,
    pub source: authored::Shared<String>,
    pub warnings: Vec<Issue>,
}

struct VerifiedSource {
    source: authored::Shared<String>,
    warnings: Vec<Issue>,
    canonical_digest: [u8; 32],
    snapshot: Option<local::Snapshot>,
}

enum PreviewSource<'a> {
    Indexed(authored::EditSession<'a>),
    #[cfg(test)]
    Reference(authored::Document<'a>),
}

impl VerifiedSource {
    /// The source validated without error and reopens to the same canonical
    /// text as the project, so lowering need not validate it again.
    fn prepare(self, project: authored::Project, previous: Option<&SessionProof>) -> Candidate {
        self.prepare_checked(
            Checked::new(project).map(|checked| checked.validated().reusing(previous)),
        )
    }

    fn prepare_checked(self, checked: Session) -> Candidate {
        let mut candidate = Candidate::prepare_checked(checked, self.source, self.warnings);
        candidate.document.canonical_digest = Some(self.canonical_digest);
        candidate.retain_snapshot(self.snapshot);
        candidate
    }
}

/// A candidate after its single identity walk, or the project that failed it.
type Session = Result<Checked, Box<authored::Project>>;

impl Candidate {
    pub fn parse(source: String) -> Result<Self, Issue> {
        let snapshot = Self::open_snapshot(source)?;
        let document = snapshot.document(snapshot.text()).expect("opened source");
        let (warnings, validation) = Self::validated_reader(&document)?;
        let project = document.project;
        let canonical = authored::serialize(&project);
        let digest = Sha256::digest(&canonical).into();
        let mut candidate = Self::prepare_validated(project, snapshot.shared_text(), warnings);
        candidate.document.canonical_digest = Some(digest);
        candidate.retain_snapshot(Some(local::Snapshot::new(
            snapshot,
            canonical.len(),
            validation,
        )));
        Ok(candidate)
    }

    /// Restore identities when the copy exactly matches a typed predecessor.
    /// The recovery worker owns the bytes. Ordinary edits never decode history.
    pub(crate) fn recover(source: String, predecessor: Option<&[u8]>) -> Result<Self, Issue> {
        if let Some(bytes) = predecessor
            && let Ok(saved) = decode(bytes)
            && saved.source == source
        {
            return Ok(saved);
        }
        Self::parse(source)
    }

    fn validated_reader(input: &authored::Document<'_>) -> Result<local::Readback, Issue> {
        let (report, proof) = authored::validation::diagnostics_for_placement_edits(input);
        Ok((Self::report_warnings(report, input.source.text)?, proof))
    }

    fn report_warnings(
        report: authored::validation::Diagnostics<'_>,
        source: &str,
    ) -> Result<Vec<Issue>, Issue> {
        let mut warnings: Vec<_> = report
            .hints
            .iter()
            .map(|hint| Issue {
                code: hint.kind.authored_code(),
                message: hint.hint.clone(),
                hint: hint.hint.clone().into(),
                span: Some(hint.span),
                related: Box::default(),
                owner: None,
            })
            .collect();
        for finding in report.findings {
            if finding.severity() == Severity::Error {
                return Err(Issue::from(finding).located(source));
            }
            warnings.push(finding.into());
        }
        Ok(warnings)
    }

    pub(crate) fn parse_edit(source: String, previous: &authored::Project) -> Result<Self, Issue> {
        Self::read_replacement(Self::open_snapshot(source)?, previous, |_| Ok(None))
    }

    /// Reuse the installed reader only for the exact source and project it
    /// describes. Structural replacements still take the full parse path.
    pub(crate) fn parse_edit_in_session(
        patch: SourcePatch,
        previous: &ClipDocument,
        original: &str,
        identify: impl FnOnce(
            &authored::OwnedEditSession,
            authored::EditOwner,
        ) -> Option<(authored::IdentityAnchor, Option<usize>)>,
        locate: impl FnOnce(&authored::Document<'_>) -> Result<Option<authored::IdentityAnchor>, Issue>,
    ) -> Result<Self, Issue> {
        let session = previous.session.as_ref();
        let prior = session.and_then(|s| s.readback(original));
        let snapshot = prior.and_then(|reader| patch.refresh(reader));
        if let (Some(reader), Some(prior), Some(session)) = (&snapshot, prior, session)
            && !patch.ranges.is_empty()
            && let Some(owner) = reader.refreshed_owner()
            && let Some((anchor, slot)) = identify(reader, owner)
            && let Some(checked) = authored::reconcile_local_checked(
                &previous.project,
                prior,
                reader,
                anchor,
                owner,
                session,
            )
            && let Some(local) = Self::finish_local(
                local::StagedEdit::Source(checked),
                session,
                reader.clone(),
                owner,
                slot,
                Some(&patch.ranges),
            )
        {
            return local;
        }
        let snapshot = match snapshot {
            Some(snapshot) => snapshot,
            None => Self::open_snapshot(patch.render(original))?,
        };
        Self::read_replacement(snapshot, &previous.project, locate)
    }

    fn read_replacement(
        snapshot: authored::OwnedEditSession,
        previous: &authored::Project,
        locate: impl FnOnce(&authored::Document<'_>) -> Result<Option<authored::IdentityAnchor>, Issue>,
    ) -> Result<Self, Issue> {
        let (snapshot, checked) = snapshot.with_document(|input| {
            Ok::<_, Issue>((locate(input)?, Self::validated_reader(input)?))
        });
        let (anchor, (warnings, validation)) = checked?;
        let project = snapshot
            .reconcile_with_anchor(previous, anchor)
            .map_err(|error| Issue::refusal("authored.identity", error.to_string()))?;
        let canonical = authored::serialize(&project);
        let mut next = Self::prepare_validated(project, snapshot.shared_text(), warnings);
        next.document.canonical_digest = Some(Sha256::digest(&canonical).into());
        next.retain_snapshot(Some(local::Snapshot::new(
            snapshot,
            canonical.len(),
            validation,
        )));
        Ok(next)
    }

    pub fn from_project(project: authored::Project) -> Result<Self, Issue> {
        Self::from_edit(project, |document| Ok(document.source.text.to_owned()))
    }

    /// Accept an editor's source-preserving change only if reopening produces
    /// the same canonical document as the typed edit with its session IDs.
    pub(crate) fn from_edit(
        project: authored::Project,
        edit: impl FnOnce(&authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        Self::from_edit_reusing(project, None, edit)
    }

    /// As [`Self::from_edit`], reusing what preparing the previous document built.
    pub(crate) fn from_edit_reusing(
        project: authored::Project,
        previous: Option<&SessionProof>,
        edit: impl FnOnce(&authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let verified =
            authored::with_serialized_edit_session(&project, Default::default(), |session| {
                Self::verify_edit(PreviewSource::Indexed(session), edit)
            })??;
        Ok(verified.prepare(project, previous))
    }

    /// A source splice has already used the bounded writer for its owner.
    /// Reopen the final text exactly once and check the complete readback
    /// before preserving identities from the edited tree.
    pub(crate) fn from_splice(project: authored::Project, source: String) -> Result<Self, Issue> {
        Self::from_splice_reusing(project, None, source)
    }

    pub(crate) fn from_splice_reusing(
        project: authored::Project,
        previous: Option<&SessionProof>,
        source: String,
    ) -> Result<Self, Issue> {
        let verified = Self::verify_splice(source, &authored::serialize(&project))?;
        Ok(verified.prepare(project, previous))
    }

    /// Validate the reopened edit once. The editor's own validation runs
    /// only when this fails, so its refusal keeps precedence.
    pub(crate) fn from_preview(
        editor: &authored::ops::Editor,
        gesture: &authored::ops::Gesture,
        previous: Option<&SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let (staged, result) = editor
            .with_deferred_preview_session(gesture, |project, session| {
                Self::verify_edit(PreviewSource::Indexed(session), |doc| edit(project, doc))
            })
            .map_err(Issue::from)?;
        match result {
            Ok(verified) => {
                Ok(verified.prepare_checked(Ok(staged.into_validated().reusing(previous))))
            }
            Err(issue) => {
                staged.validate().map_err(Issue::from)?;
                Err(issue)
            }
        }
    }

    /// The editor path before deferred validation, kept as the reference
    /// for differential tests.
    #[cfg(test)]
    pub(crate) fn from_preview_reference(
        editor: &authored::ops::Editor,
        gesture: &authored::ops::Gesture,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let (project, result) = editor
            .with_preview_document(gesture, |project, document| {
                Self::verify_edit(PreviewSource::Reference(document), |doc| edit(project, doc))
            })
            .map_err(Issue::from)?;
        let verified = result?;
        let mut candidate =
            Self::prepare_reference(project, verified.source.into_inner(), verified.warnings);
        candidate.document.canonical_digest = Some(verified.canonical_digest);
        Ok(candidate)
    }

    fn verify_edit(
        preview: PreviewSource<'_>,
        edit: impl FnOnce(&authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<VerifiedSource, Issue> {
        let document = match &preview {
            PreviewSource::Indexed(session) => session.document(),
            #[cfg(test)]
            PreviewSource::Reference(document) => document,
        };
        let source = edit(document)?;
        let canonical = document.source.text;
        if source != canonical {
            drop(preview);
            return Self::verify_splice(source, canonical);
        }
        let (warnings, validation) = Self::validated_reader(document)?;
        let mut verified =
            Self::check_roundtrip(source.into(), warnings, &document.project, canonical, None)?;
        verified.snapshot = match preview {
            PreviewSource::Indexed(session) => {
                let reader = authored::OwnedEditSession::from_session(session);
                verified.source = reader.shared_text();
                Some(local::Snapshot::new(reader, canonical.len(), validation))
            }
            #[cfg(test)]
            PreviewSource::Reference(_) => None,
        };
        Ok(verified)
    }

    fn verify_splice(source: String, canonical: &str) -> Result<VerifiedSource, Issue> {
        let (snapshot, result) = Self::open_snapshot(source)?.with_document(Self::validated_reader);
        let (warnings, validation) = result?;
        Self::check_roundtrip(
            snapshot.shared_text(),
            warnings,
            snapshot.project(),
            canonical,
            Some(local::Snapshot::new(
                snapshot.clone(),
                canonical.len(),
                validation,
            )),
        )
    }

    fn check_roundtrip(
        source: authored::Shared<String>,
        warnings: Vec<Issue>,
        parsed: &authored::Project,
        canonical: &str,
        snapshot: Option<local::Snapshot>,
    ) -> Result<VerifiedSource, Issue> {
        if authored::serialize(parsed) != canonical {
            return Err(Issue::refusal(
                "authored.roundtrip",
                "Cannot reopen this edit without changing the document",
            ));
        }
        Ok(VerifiedSource {
            source,
            warnings,
            canonical_digest: Sha256::digest(canonical).into(),
            snapshot,
        })
    }

    /// The source itself, or a copy that reopens to the same canonical
    /// text, passed semantic validation without error.
    fn prepare_validated(
        project: authored::Project,
        source: authored::Shared<String>,
        warnings: Vec<Issue>,
    ) -> Self {
        Self::prepare_checked(
            Checked::new(project).map(Checked::validated),
            source,
            warnings,
        )
    }

    /// Lower with a fresh identity walk and lowering's own validation.
    #[cfg(test)]
    pub(crate) fn prepare_reference(
        mut project: authored::Project,
        source: String,
        warnings: Vec<Issue>,
    ) -> Self {
        let lowered = project.prepare_playback();
        Self::prepare_lowered(project, lowered, source.into(), warnings)
    }

    fn prepare_checked(
        checked: Session,
        source: authored::Shared<String>,
        warnings: Vec<Issue>,
    ) -> Self {
        let (project, lowered, session) = match checked {
            Ok(checked) => {
                let prepared = checked.prepare();
                (prepared.project, prepared.score, Some(prepared.proof))
            }
            Err(project) => (*project, Err(LowerError::InvalidProject), None),
        };
        let mut candidate = Self::prepare_lowered(project, lowered, source, warnings);
        candidate.document.session = session.map(Into::into);
        candidate
    }

    fn prepare_lowered(
        project: authored::Project,
        lowered: Result<ast::Project, LowerError>,
        source: authored::Shared<String>,
        warnings: Vec<Issue>,
    ) -> Self {
        let dormant: std::collections::HashSet<_> = warnings
            .iter()
            .filter(|issue| issue.code == "authored.hosted_receiver_changed")
            .filter_map(|issue| issue.owner.as_deref())
            .collect();
        let dormant_hosted_automation = if dormant.is_empty() {
            Vec::new()
        } else {
            project
                .definitions()
                .filter(|clip| dormant.contains(clip.name.as_str()))
                .map(|clip| clip.id)
                .collect()
        };
        let (score, playback_gap) = match lowered {
            Ok(score) => (score, None),
            Err(error) => {
                let (code, owner, form) = match &error {
                    LowerError::NotYetPlayable { owner, form } => (
                        "not_yet_playable",
                        Some(owner.clone()),
                        Some(format!("{form:?}")),
                    ),
                    _ => ("lowering_failed", None, None),
                };
                let gap = PlaybackGap {
                    code: code.into(),
                    owner,
                    form,
                    message: error.to_string(),
                };
                // The UI still needs a title and a transport clock. There is
                // deliberately no earlier score to start or export.
                let mut shell =
                    crate::commands::new_project_document(project.name.clone().unwrap_or_default());
                shell.properties = project.properties();
                (shell, Some(gap))
            }
        };
        Self {
            document: ClipDocument {
                canonical_digest: None,
                inspection_targets: Default::default(),
                session: None,
                project,
                playback_gap,
                dormant_hosted_automation,
            },
            score,
            source,
            warnings,
        }
    }
}

/// Use authored owners for history, including projects that cannot lower.
/// A shared definition can affect several tracks. Report each one once.
pub(crate) fn changes(
    before: &authored::Project,
    after: &authored::Project,
) -> oc_dsl::change::ChangeSet {
    use oc_dsl::change::{Change, ChangeSet, MAX_CHANGES};
    use std::collections::{BTreeMap, BTreeSet};
    let old: BTreeMap<_, _> = before.tracks.iter().map(|row| (&row.name, row)).collect();
    let new: BTreeMap<_, _> = after.tracks.iter().map(|row| (&row.name, row)).collect();
    let old_clips: BTreeMap<_, _> = before.clips.iter().map(|clip| (&clip.name, clip)).collect();
    let changed: BTreeSet<_> = after
        .clips
        .iter()
        .filter(|clip| old_clips.get(&clip.name).copied() != Some(*clip))
        .map(|clip| &clip.name)
        .collect();
    let mut changes = vec![];
    for row in &before.tracks {
        if !new.contains_key(&row.name) {
            changes.push(Change::TrackRemoved {
                track: row.name.clone(),
            });
        }
    }
    for row in &after.tracks {
        let track = row.name.clone();
        let Some(prior) = old.get(&track) else {
            changes.push(Change::TrackAdded { track });
            continue;
        };
        let uses_changed=row.placements.iter().any(|p|matches!(&p.content,authored::PlacedContent::Shared(r) if changed.contains(&r.name)));
        if prior.placements != row.placements || uses_changed {
            changes.push(Change::ClipsEdited { track, span: None });
        } else if *prior != row {
            changes.push(Change::TrackChanged { track });
        }
    }
    if before.clock != after.clock || before.export != after.export {
        changes.push(Change::ProjectSettings);
    }
    if before.name != after.name {
        changes.push(Change::ProjectRenamed {
            from: before.name.clone(),
            to: after.name.clone(),
        });
    }
    if before.master != after.master {
        changes.push(Change::MasterChanged);
    }
    for bus in &after.buses {
        if before
            .buses
            .iter()
            .any(|prior| prior.name == bus.name && prior != bus)
        {
            changes.push(Change::BusChanged {
                bus: bus.name.clone(),
            });
        }
    }
    for preset in &after.presets {
        if before
            .presets
            .iter()
            .any(|prior| prior.name == preset.name && prior != preset)
        {
            changes.push(Change::PresetChanged {
                preset: preset.name.clone(),
            });
        }
    }
    let more = changes.len().saturating_sub(MAX_CHANGES) as u32;
    changes.truncate(MAX_CHANGES);
    ChangeSet { changes, more }
}

#[derive(Default)]
struct ClipInstallation {
    delta: Option<ScoreDelta>,
    ranges: Option<Vec<super::SourceEdit>>,
    restores_batch_base: bool,
}

impl AppStateInner {
    pub(crate) fn require_score(&self) -> Result<(), String> {
        if self.authored.is_some() {
            Err(SCORE_ONLY.into())
        } else {
            Ok(())
        }
    }
    pub(crate) fn require_playback(&self) -> Result<(), String> {
        if let Some(gap) = self.authored.as_ref().and_then(|d| d.playback_gap.as_ref()) {
            return Err(gap.message.clone());
        }
        Ok(())
    }
    /// Returning to the base cancels publication, but a previous preparation
    /// is still stale even though the source and revision match again.
    pub(crate) fn clip_batch_edited(&self) -> bool {
        self.transaction
            .as_ref()
            .is_some_and(|batch| batch.base_epoch != self.content_epoch)
    }

    /// Publish a structured action only when it introduces no playback gap.
    /// Source edits and recovery can keep unplayable text available for repair.
    pub(crate) fn commit_playable_clip(
        &mut self,
        next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
        same_gap: impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool,
    ) -> Result<Option<super::PreviousDocument>, Issue> {
        self.commit_clip_with_policy(next, edit, expected, owner, Some(same_gap))
    }

    fn check_clip_transposition(
        &self,
        next: &Candidate,
        delta: Option<&ScoreDelta>,
    ) -> Result<(), Issue> {
        use oc_engine::stretch::{
            check_transposition_changes, check_transposition_changes_for_tracks,
        };
        let transposition = if let Some(delta) = delta.filter(|delta| !delta.global) {
            let dirty: std::collections::HashSet<_> =
                delta.changed.iter().chain(&delta.added).collect();
            if dirty.is_empty() {
                Ok(())
            } else {
                check_transposition_changes_for_tracks(
                    &self.project,
                    next.score
                        .tracks
                        .iter()
                        .filter(|track| dirty.contains(&track.name)),
                    self.audio.sample_rate,
                )
            }
        } else {
            check_transposition_changes(&self.project, &next.score, self.audio.sample_rate)
        };
        transposition.map_err(|message| Issue::refusal("clip.playback", message))
    }

    fn clip_score_delta(&self, next: &Candidate, unchanged_score: bool) -> Option<ScoreDelta> {
        let current = self.authored.as_ref()?;
        (current.playback_gap.is_none()
            && next.document.playback_gap.is_none()
            && self.mixer_touch.is_none())
        .then(|| {
            if unchanged_score {
                ScoreDelta::default()
            } else {
                ScoreDelta::between(&self.project, &next.score)
            }
        })
    }

    fn restore_clip_batch_base(&self, next: &mut Candidate) -> bool {
        let Some(batch) = &self.transaction else {
            return false;
        };
        let Some(base) = &batch.authored else {
            return false;
        };
        if !next
            .document
            .same_source(&next.source, Some(base), &batch.dsl_source)
        {
            return false;
        }
        // History and playback must see the same original identities and score
        // when an edit within a batch returns to its starting text.
        let high_water = next.document.project.identity_high_water;
        next.document = base.clone();
        next.document.project.identity_high_water =
            next.document.project.identity_high_water.max(high_water);
        next.source = batch.dsl_source.clone();
        next.score = batch.project.clone();
        true
    }

    pub(crate) fn commit_clip(
        &mut self,
        next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
    ) -> Result<Option<super::PreviousDocument>, String> {
        self.commit_clip_with_policy(
            next,
            edit,
            expected,
            owner,
            None::<fn(&PlaybackGap, &PlaybackGap) -> bool>,
        )
        .map_err(|issue| issue.message)
    }

    fn commit_clip_with_policy(
        &mut self,
        mut next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
        same_gap: Option<impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool>,
    ) -> Result<Option<super::PreviousDocument>, Issue> {
        let publication = |message| Issue::refusal("clip.publication", message);
        self.refuse_in_preview().map_err(publication)?;
        let current = self
            .authored
            .as_ref()
            .ok_or_else(|| publication("Expected a clip document".into()))?;
        if expected != self.revision {
            return Err(publication("Document revision changed".into()));
        }
        if let Some(batch) = &self.transaction
            && Some(batch.owner.as_str()) != owner
        {
            return Err(publication(
                "Another editor owns the active transaction".into(),
            ));
        }
        let local = next
            .document
            .local_edit_from(current)
            .map(|(owner, ranges)| (owner, ranges.to_vec()));
        let unchanged_source = local.is_none() && self.dsl_source == next.source;
        let restores_batch_base = !unchanged_source && self.restore_clip_batch_base(&mut next);
        let structured = same_gap.is_some();
        if let Some(same_gap) = same_gap
            && let Some(gap) = &next.document.playback_gap
            && !current
                .playback_gap
                .as_ref()
                .is_some_and(|old| same_gap(old, gap))
        {
            return Err(Issue::refusal("clip.playback", gap.message.clone()));
        }
        if unchanged_source {
            return Ok(None);
        }
        let unchanged_score = !restores_batch_base && current.same_content(&next.document);
        if unchanged_score {
            // Comments and formatting never replace the established identities.
            let fresh = next.document.session.take();
            next.document = current.clone();
            if let Some(session) = &mut next.document.session {
                session.rebind(fresh, &next.document.project);
            }
            next.score = self.project.clone();
        }
        let delta = (!restores_batch_base && (structured || local.is_some() || unchanged_score))
            .then(|| self.clip_score_delta(&next, unchanged_score))
            .flatten();
        if structured {
            self.check_clip_transposition(&next, delta.as_ref())?;
        }
        next.document.project.identity_high_water = next
            .document
            .project
            .identity_high_water
            .max(current.project.identity_high_water);
        let before = match &self.transaction {
            Some(batch) => (
                batch
                    .authored
                    .as_ref()
                    .ok_or_else(|| publication("Workspace changed".into()))?,
                batch.dsl_source.as_str(),
            ),
            None => (current, self.dsl_source.as_str()),
        };
        // A turn retains its base-to-tip edit and a separate inverse for
        // each provisional step. Prepare both before updating the workspace.
        let owner = local.as_ref().map(|(owner, _)| *owner);
        let ranges = local
            .map(|(_, ranges)| ranges)
            .unwrap_or_else(|| source_edits(&self.dsl_source, &next.source));
        let batch_ranges = (self.transaction.is_some()
            && !current.same_source(&self.dsl_source, Some(before.0), before.1))
        .then(|| {
            owner
                .and_then(|owner| {
                    next.document
                        .local_ranges_since(before.0, before.1, &next.source, owner)
                })
                .unwrap_or_else(|| source_edits(before.1, &next.source))
        });
        let entry = self
            .undo
            .clip_entry_with_ranges(
                before,
                (&next.document, &next.source),
                edit,
                batch_ranges.as_deref().unwrap_or(&ranges),
                owner,
            )
            .map_err(publication)?;
        if let Some(batch) = &mut self.transaction {
            let tip = (&next.document.project, next.source.as_str());
            let prior = (&current.project, self.dsl_source.as_str());
            let step = owner
                .and_then(|owner| {
                    delta::local_inverse(
                        tip,
                        prior,
                        &ranges,
                        owner,
                        (next.document.integrity()?, current.integrity()?),
                    )
                })
                .unwrap_or_else(|| delta::inverse(tip, prior, &ranges))
                .map_err(publication)?;
            let budget = SourceLimits::default().document.max_decoded_bytes;
            if step.len() + batch.clip_steps.iter().map(Vec::len).sum::<usize>() > budget {
                return Err(publication(
                    "Finish this transaction before making more edits.".into(),
                ));
            }
            batch.clip_steps.push(step);
            batch.clip_entry = Some(entry);
        } else {
            self.undo.push_clip_entry(entry);
        }
        Ok(Some(self.install_clip(
            next,
            ClipInstallation {
                delta,
                ranges: Some(ranges),
                restores_batch_base,
            },
        )))
    }
    pub(super) fn undo_clip_step(&mut self) -> Result<(String, super::PreviousDocument), String> {
        let batch = self.transaction.as_mut().ok_or("no active transaction")?;
        let previous = batch.clip_steps.last();
        let index = self.undo.undo.len().checked_sub(batch.clip_undos + 1);
        let base = index.and_then(|index| self.undo.undo.get(index));
        let bytes = previous
            .or_else(|| base.map(|entry| &entry.inverse))
            .ok_or("Nothing to undo")?;
        let (candidate, owner) = history::apply_step(
            bytes,
            self.authored.as_ref().ok_or("Workspace changed")?,
            &self.dsl_source,
        )?;
        let entry = self.undo.clip_entry_for_owner(
            (
                batch.authored.as_ref().ok_or("Workspace changed")?,
                &batch.dsl_source,
            ),
            (&candidate.document, &candidate.source),
            UndoEdit::new(batch.label.clone(), super::UndoScope::Project)
                .by(crate::edit_history::Author::from_caller(&batch.owner)),
            owner,
        )?;
        if batch.clip_steps.pop().is_none() {
            batch.clip_undos += 1;
        }
        batch.clip_entry = Some(entry);
        let label = batch.label.clone();
        let previous = self.install_history_step(candidate);
        Ok((label, previous))
    }

    fn install_history_step(&mut self, mut candidate: Candidate) -> super::PreviousDocument {
        let ranges = self
            .authored
            .as_ref()
            .and_then(|doc| candidate.document.local_edit_from(doc))
            .map(|(_, ranges)| ranges.to_vec());
        let restores_batch_base = self.restore_clip_batch_base(&mut candidate);
        let delta = (ranges.is_some() && !restores_batch_base)
            .then(|| self.clip_score_delta(&candidate, false))
            .flatten();
        self.install_clip(
            candidate,
            ClipInstallation {
                delta,
                ranges,
                restores_batch_base,
            },
        )
    }

    fn install_clip(
        &mut self,
        next: Candidate,
        installation: ClipInstallation,
    ) -> super::PreviousDocument {
        let ClipInstallation {
            delta,
            ranges,
            restores_batch_base,
        } = installation;
        let before = DocumentBase::capture(self);
        let high_water = self
            .authored
            .as_ref()
            .map_or(0, |previous| previous.project.identity_high_water)
            .max(next.document.project.identity_high_water);
        if let Some(batch) = &mut self.transaction
            && restores_batch_base
        {
            batch.clip_entry = None;
        }
        let mut previous = self.replace_document(Some(next.document), next.score, next.source);
        if let Some(document) = &mut self.authored {
            document.project.identity_high_water = high_water;
        }
        let duration_seconds =
            self.resync_after_document_edit(delta.as_ref().map(|delta| (&previous.project, delta)));
        if let Some(batch) = &mut self.transaction
            && batch.clip_entry.is_none()
        {
            batch.changed = false;
            self.dirty = batch.dirty;
        }
        previous.publication = Some(super::ClipPublication {
            before,
            after: DocumentBase::capture(self),
            ranges,
            duration_seconds,
        });
        previous
    }
    pub(super) fn restore_clip_level(
        &mut self,
        level: usize,
    ) -> Result<super::PreviousDocument, String> {
        if self.transaction.is_some() {
            return Err("Finish the clip transaction before moving history".into());
        }
        let candidate = self.undo.clip_level(
            level,
            self.authored.as_ref().ok_or("Workspace changed")?,
            &self.dsl_source,
        )?;
        let previous = self.install_history_step(candidate);
        // Only committed history restores may clear the edit's dirty flag.
        // Transactions, recovery and discard have their own policy.
        self.dirty = !self.saved_clip.matches(
            self.file_path.as_deref(),
            &self.dsl_source,
            self.authored.as_ref().and_then(ClipDocument::source_key),
        );
        Ok(previous)
    }
}

/// Refuse score commands before native gestures, imports or recording can
/// start. Publication also checks the document under the state lock.
pub(crate) fn guard_desktop<R: tauri::Runtime>(
    handler: impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    use tauri::Manager;
    move |invoke| {
        let name = invoke.message.command();
        if !clip_command(name)
            && invoke
                .message
                .webview()
                .state::<super::AppState>()
                .lock_inner()
                .authored
                .is_some()
        {
            invoke.resolver.reject(SCORE_ONLY);
            return true;
        }
        handler(invoke)
    }
}

fn clip_command(name: &str) -> bool {
    name.starts_with("sessions_")
        || name.starts_with("workspace")
        || name.starts_with("history_")
        || (name.starts_with("ai_")
            && !matches!(
                name,
                "ai_apply_edit" | "ai_build_context" | "ai_build_generate_context"
            ))
        || matches!(
            name,
            "set_loop_region"
                | "set_punch_region"
                | "set_click"
                | "set_input_io"
                | "set_input_monitor"
                | "set_audio_io"
                | "set_midi_config"
                | "set_midi_record_settings"
                | "local_content_summary"
                | "local_content_listing"
                | "local_content_scan"
                | "project_compatibility_report"
                | "network_settings"
                | "network_diagnose"
                | "network_save"
                | "network_test"
                | "preferences_export"
                | "preferences_import"
                | "set_performance_settings"
                | "list_library_patches"
                | "list_patch_preferences"
                | "set_patch_favorite"
                | "plugin_index_status"
                | "open_folder_privacy_settings"
                | "storage_scan"
                | "open_storage_folder"
                | "export_diagnostics"
                | "reveal_diagnostics"
                | "clip_project"
                | "update_clip_source"
                | "clip_operation"
                | "clip_clock"
                | "clip_create"
                | "clip_label"
                | "clip_notes"
                | "clip_edit_output"
                | "clip_edit_mixer_node"
                | "clip_route_options"
                | "clip_detector_ports"
                | "clip_hosted_automation_controls"
                | "create_clip_hosted_automation"
                | "open_plugin_gui"
                | "close_plugin_gui"
                | "open_insert_automation_controls"
                | "poll_insert_automation_editor"
                | "close_insert_automation_editor"
                | "create_insert_automation_clip"
                | "clip_automation_points"
                | "clip_sample_settings"
                | "clip_instrument_sources"
                | "clip_add_instrument"
                | "clip_replace_preset"
                | "new_project_at"
                | "open_file"
                | "save_file"
                | "move_project"
                | "terminal_edit_answer"
                | "get_project"
                | "get_dsl_source"
                | "get_undo_state"
                | "list_recoveries"
                | "restore_recovery"
                | "discard_recovery"
                | "diff_dsl"
                | "get_transport_state"
                | "transport_play"
                | "transport_seek"
                | "transport_stop"
                | "transport_pause"
                | "transport_mute"
                | "transport_unmute"
                | "render_offline"
                | "render_audio"
                | "render_stems"
                | "cancel_export"
                | "export_target_exists"
                | "export_capabilities"
                | "reveal_export"
                | "get_ab_audition_state"
                | "project_build_progress"
                | "meter_snapshot"
                | "set_monitor_mono"
                | "reset_meter_clip"
                | "set_spectrum"
                | "audio_clip_peaks"
                | "audio_file_preview"
                | "preview_authored"
                | "clip_track_solo"
                | "preview_saved_audition"
                | "open_saved_audition_render"
                | "stop_audition"
                | "pause_audition"
                | "resume_audition"
                | "claim_web_audio"
                | "release_web_audio"
                | "get_audio_io"
                | "get_audio_config"
                | "list_audio_devices"
                | "list_audio_io"
                | "get_midi_activity"
                | "get_midi_config"
                | "list_midi_ports"
                | "devices_catalog"
                | "device_presets"
                | "plugin_catalog"
                | "plugin_search"
                | "poll_plugin_host_events"
                | "poll_plugin_gui_closed"
                | "soundfonts_list"
                | "sound_packs_list"
                | "list_content_libraries"
                | "local_sample_search"
                | "local_sample_preview"
                | "sample_market_search"
                | "sample_preview"
                | "sample_market_providers"
                | "preview_state"
                | "session_audio_settings"
                | "session_audio_save"
                | "load_ai_config"
                | "save_ai_config"
                | "app_info"
                | "take_startup_project"
                | "peek_project_open_request"
                | "acknowledge_project_open_request"
                | "open_url"
                | "reveal_path"
                | "storage_report"
                | "performance_facts"
                | "discard_unsaved"
                | "prepare_quit"
                | "quit_now"
        )
}

#[cfg(test)]
mod tests;
