//! A clip workspace owns its source and identities. Only a checked, disposable
//! playback projection reaches the engine. History pairs authored changes
//! with exact source changes so reopening keeps session identities.
use super::{AppState, AppStateInner, SourceEdit};
use crate::commands::DocumentBase;
use oc_dsl::{
    ast,
    authored::{
        self, SessionProof,
        lowering::{Checked, LowerError},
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

mod declarations;
mod delta;
mod history;
pub(crate) use history::CollectedClip;
pub(crate) mod inspection;
mod local;
pub(crate) mod placement;
mod publication;
pub(crate) mod selector;
pub(crate) mod splice;
pub(crate) use delta::{MAX_TEXT_EDITS, same_clip, same_placement, same_position, source_edits};
#[cfg(test)]
use history::apply_history;
pub(super) use history::checkpoints::Checkpoints;
use history::decode;
pub(super) use history::{
    check_row_framing, entry_changes, journal_head, protect_clip_branch, recoverable_branch_head,
    reverse_patch, typed_head, window_patch,
};
pub(crate) use local::{ClipSession, EditSource};
pub(crate) use oc_dsl::change::describe_authored as changes;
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
    /// Shared by snapshots of this document, and populated by inspection.
    #[serde(skip)]
    pub(crate) inspection: Arc<inspection::Cache>,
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

    #[cfg(test)]
    pub(crate) fn publish(
        self,
        inner: &mut AppStateInner,
        sample_rate: u32,
        capabilities: &Arc<Capabilities>,
    ) {
        self.publish_receipt(inner, sample_rate, capabilities, false);
    }

    fn publish_receipt(
        self,
        inner: &mut AppStateInner,
        sample_rate: u32,
        capabilities: &Arc<Capabilities>,
        validated: bool,
    ) {
        if self.sample_rate == sample_rate
            && self == Self::capture(inner)
            && !capabilities.native_outputs.is_empty()
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static GENERATION: AtomicU64 = AtomicU64::new(1);
            inner.route_facts = Some(Arc::new(PreparedRouteFacts {
                stamp: self,
                capabilities: Arc::clone(capabilities),
                validated,
                generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            }));
        }
    }
}

/// Pair the prepared project with its stamp in the same state capture.
pub(crate) struct RouteFactsSource {
    stamp: RouteFactsStamp,
    project: authored::Project,
}

impl RouteFactsSource {
    pub(crate) fn capture(inner: &AppStateInner) -> Option<Self> {
        Some(Self {
            stamp: RouteFactsStamp::capture(inner),
            project: inner.authored.as_ref()?.project.clone(),
        })
    }

    pub(crate) fn project(&self) -> &authored::Project {
        &self.project
    }

    pub(crate) fn prepare(
        &self,
        state: &AppState,
        sample_rate: u32,
        root: Option<&Path>,
    ) -> Result<Arc<Capabilities>, String> {
        let capabilities = Arc::new(oc_engine::authored_routes::capabilities(
            &self.project,
            sample_rate,
            root,
        )?);
        oc_engine::authored_routes::validate_captured(&self.project, &capabilities)?;
        self.stamp
            .publish_receipt(&mut state.lock_inner(), sample_rate, &capabilities, true);
        Ok(capabilities)
    }
}

/// Host facts live outside the document and history. Keep one receipt from
/// explicit native preparation for the current document and device rate.
pub(crate) struct PreparedRouteFacts {
    stamp: RouteFactsStamp,
    capabilities: Arc<Capabilities>,
    validated: bool,
    generation: u64,
}

impl PreparedRouteFacts {
    fn for_current(inner: &AppStateInner, stamp: RouteFactsStamp) -> Option<&Arc<Self>> {
        inner
            .route_facts
            .as_ref()
            .filter(|facts| facts.stamp == stamp)
    }
}

/// Capture the routing authority even when preparation has yet to supply facts.
#[derive(Clone)]
pub(crate) struct RouteFactsRead {
    stamp: RouteFactsStamp,
    receipt: Option<Arc<PreparedRouteFacts>>,
}

impl RouteFactsRead {
    pub(crate) fn capture(inner: &AppStateInner) -> Self {
        let stamp = RouteFactsStamp::capture(inner);
        Self {
            stamp,
            receipt: PreparedRouteFacts::for_current(inner, stamp).cloned(),
        }
    }

    pub(crate) fn capabilities(&self) -> &Capabilities {
        static UNKNOWN: LazyLock<Capabilities> = LazyLock::new(Capabilities::default);
        self.receipt
            .as_ref()
            .map(|receipt| receipt.capabilities.as_ref())
            .unwrap_or(&UNKNOWN)
    }

    /// A route page is bound to this native inventory and device rate.
    pub(crate) fn read_epoch(&self) -> (u32, u64) {
        (
            self.stamp.sample_rate,
            self.receipt
                .as_ref()
                .map_or(0, |receipt| receipt.generation),
        )
    }

    /// Reuse native validation for a gain or level change on the same output.
    /// The caller must keep the owner and output selector and recheck this
    /// receipt at publication.
    pub(crate) fn covers_mix_edit(
        &self,
        before: &authored::OutputMix,
        after: &authored::OutputMix,
    ) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|receipt| receipt.validated)
            && before.same_dependencies(after)
    }

    pub(crate) fn check(&self, inner: &AppStateInner) -> Result<(), Issue> {
        let stamp = RouteFactsStamp::capture(inner);
        let same_facts = match (&self.receipt, PreparedRouteFacts::for_current(inner, stamp)) {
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
    fn new(
        project: authored::Project,
        playback_gap: Option<PlaybackGap>,
        warnings: &[Issue],
    ) -> Self {
        let dormant_hosted_automation = Candidate::reported_dormant(&project, warnings);
        Self {
            project,
            canonical_digest: None,
            inspection: Default::default(),
            session: None,
            playback_gap,
            dormant_hosted_automation,
        }
    }

    // A mismatch rules out a formatting-only edit without writing both
    // documents under the workspace lock. A match never establishes equality.
    fn same_content(&self, other: &Self) -> bool {
        if self.project.clips.len() != other.project.clips.len()
            || self.project.tracks.len() != other.project.tracks.len()
        {
            return false;
        }
        if let (Some(previous), Some(next)) = (&self.session, &other.session)
            && let Some(unchanged) = next.same_content_from(previous)
        {
            return unchanged;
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

    pub(crate) fn inspection_targets(&self) -> &inspection::TargetIndex {
        self.inspection
            .targets
            .get_or_init(|| inspection::TargetIndex::new(&self.project))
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placements: Vec<authored::lowering::PlacementProcessing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_placements: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placement_fields: Vec<PlacementFieldLocation>,
}

impl PlaybackGap {
    pub(crate) fn same_cause(&self, other: &Self) -> bool {
        // A truncated report cannot prove that its omitted causes survived an edit.
        if self.omitted_placements.is_some() || other.omitted_placements.is_some() {
            return false;
        }
        if self.placements.is_empty() || other.placements.is_empty() {
            return self == other;
        }
        fn occurrence(
            gap: &authored::lowering::PlacementProcessing,
        ) -> (authored::TrackId, authored::PlacementId, authored::ClipId) {
            (gap.row_id, gap.placement_id, gap.clip_id)
        }
        let previous: std::collections::BTreeMap<_, _> = other
            .placements
            .iter()
            .map(|gap| (occurrence(gap), gap))
            .collect();
        self.placements.len() == other.placements.len()
            && self.placements.iter().all(|gap| {
                previous.get(&occurrence(gap)).is_some_and(|prior| {
                    gap.fields == prior.fields && gap.clip_kind == prior.clip_kind
                })
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlacementFieldLocation {
    pub placement_id: authored::PlacementId,
    pub field: authored::lowering::PlacementProcessingField,
    pub start: usize,
    pub end: usize,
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
    pub(crate) fn located(mut self, source: &str) -> Self {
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

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub document: ClipDocument,
    /// A scoped edit may prove that it retains the installed score.
    /// Its session must still identify the live predecessor at publication.
    score: Option<ast::Project>,
    pub source: authored::Shared<String>,
    pub warnings: Vec<Issue>,
    structural_ranges: Option<(authored::OwnedEditSession, Vec<SourceEdit>)>,
}

pub(crate) struct PreparedClip {
    pub document: ClipDocument,
    pub score: ast::Project,
    pub source: authored::Shared<String>,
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
    pub(crate) fn retain_structural_ranges(
        &mut self,
        previous: Option<&authored::OwnedEditSession>,
        ranges: Vec<SourceEdit>,
    ) {
        if !ranges.is_empty()
            && let Some(reader) = previous
        {
            self.structural_ranges = Some((reader.clone(), ranges));
        }
    }

    pub(crate) fn with_saved_header(
        mut project: authored::Project,
        source: String,
        version: &'static str,
    ) -> Result<Self, String> {
        project.version = Some(version.to_owned());
        history::prepare_history(project, source)
    }

    pub(crate) fn retain_saved_header(self, written: Option<&str>) -> Result<Self, String> {
        if self.document.project.version.is_none()
            && let Some(written) = written
        {
            let assumed = oc_dsl::version::resolve(None).map_err(|error| error.to_string())?;
            if written == assumed.number() {
                let source = oc_dsl::version::source_for_save(&self.source, None)
                    .map_err(|error| error.to_string())?
                    .into_owned();
                return Self::with_saved_header(self.document.project, source, assumed.number());
            }
        }
        Ok(self)
    }

    pub(crate) fn into_prepared(self) -> Result<PreparedClip, &'static str> {
        let score = self
            .score
            .ok_or("Expected a prepared clip playback score")?;
        Ok(PreparedClip {
            document: self.document,
            score,
            source: self.source,
        })
    }

    fn check_retained_score(&self, current: &ClipDocument) -> Result<bool, &'static str> {
        let retained = self.score.is_none();
        if retained && !self.document.retains_playback_from(current) {
            return Err("Document revision changed");
        }
        Ok(retained)
    }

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
            && oc_dsl::version::resolve(saved.document.project.version.as_deref()).is_ok()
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
        Self::parse_batch(source, previous, |_| Ok(Vec::new()))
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
                local::StagedEdit::Source {
                    checked,
                    document: Some(previous),
                },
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
        let mut next = Self::read_replacement(
            snapshot,
            &previous.project,
            previous.session.as_deref(),
            |parsed| Ok(locate(parsed)?.into_iter().collect()),
        )?;
        next.retain_structural_ranges(prior, patch.ranges);
        Ok(next)
    }

    /// Bind the exact declaration starts recorded by the splice renderer.
    pub(crate) fn parse_batch(
        source: String,
        previous: &authored::Project,
        locate: impl FnOnce(&authored::Document<'_>) -> Result<Vec<authored::IdentityAnchor>, Issue>,
    ) -> Result<Self, Issue> {
        Self::read_replacement(Self::open_snapshot(source)?, previous, None, locate)
    }

    pub(crate) fn read_replacement(
        snapshot: authored::OwnedEditSession,
        previous: &authored::Project,
        previous_proof: Option<&SessionProof>,
        locate: impl FnOnce(&authored::Document<'_>) -> Result<Vec<authored::IdentityAnchor>, Issue>,
    ) -> Result<Self, Issue> {
        let (snapshot, checked) = snapshot.with_document(|input| {
            oc_dsl::version::check_edit(
                previous.version.as_deref(),
                input.project.version.as_deref(),
            )
            .map_err(|error| Issue::refusal("project.version", error.to_string()))?;
            Ok::<_, Issue>((locate(input)?, Self::validated_reader(input)?))
        });
        let (anchors, (warnings, validation)) = checked?;
        let (checked, canonical) = snapshot
            .reconcile_checked_with_anchors(previous, &anchors)
            .map_err(|error| Issue::refusal("authored.identity", error.to_string()))?;
        let mut next = Self::prepare_checked(
            Ok(checked.validated().reusing(previous_proof)),
            snapshot.shared_text(),
            warnings,
        );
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

    /// A typed batch can reuse the declaration readback for disjoint edits.
    pub(crate) fn from_splice_readback(
        project: authored::Project,
        previous: Option<&SessionProof>,
        readback: splice::BatchReadback,
    ) -> Result<Self, Issue> {
        match readback {
            splice::BatchReadback::Indexed(snapshot) => {
                let verified =
                    Self::verify_splice_snapshot(snapshot, &authored::serialize(&project))?;
                Ok(verified.prepare(project, previous))
            }
            splice::BatchReadback::Text(source) => {
                Self::from_splice_reusing(project, previous, source)
            }
        }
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
        Self::verify_splice_snapshot(Self::open_snapshot(source)?, canonical)
    }

    fn verify_splice_snapshot(
        snapshot: authored::OwnedEditSession,
        canonical: &str,
    ) -> Result<VerifiedSource, Issue> {
        let (snapshot, result) = snapshot.with_document(Self::validated_reader);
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

    fn reported_dormant(project: &authored::Project, warnings: &[Issue]) -> Vec<authored::ClipId> {
        let dormant: std::collections::HashSet<_> = warnings
            .iter()
            .filter(|issue| issue.code == "authored.hosted_receiver_changed")
            .filter_map(|issue| issue.owner.as_deref())
            .collect();
        if dormant.is_empty() {
            Vec::new()
        } else {
            project
                .definitions()
                .filter(|clip| dormant.contains(clip.name.as_str()))
                .map(|clip| clip.id)
                .collect()
        }
    }

    fn prepare_lowered(
        project: authored::Project,
        lowered: Result<ast::Project, LowerError>,
        source: authored::Shared<String>,
        warnings: Vec<Issue>,
    ) -> Self {
        let (score, playback_gap) = match lowered {
            Ok(score) => (score, None),
            Err(error) => {
                let (code, owner, form, placements, omitted_placements) = match &error {
                    LowerError::NotYetPlayable { owner, form } => (
                        "not_yet_playable",
                        Some(owner.clone()),
                        Some(format!("{form:?}")),
                        Vec::new(),
                        None,
                    ),
                    LowerError::PlacementProcessing(report) => (
                        "project.placement_processing",
                        report.placements.first().map(|item| item.row.clone()),
                        Some("PlacementProcessing".into()),
                        report.placements.clone(),
                        (report.omitted > 0).then_some(report.omitted),
                    ),
                    _ => ("lowering_failed", None, None, Vec::new(), None),
                };
                let gap = PlaybackGap {
                    code: code.into(),
                    owner,
                    form,
                    message: error.to_string(),
                    placements,
                    omitted_placements,
                    placement_fields: Vec::new(),
                };
                // The UI still needs a title and a transport clock. There is
                // deliberately no earlier score to start or export.
                let mut shell =
                    crate::commands::new_project_document(project.name.clone().unwrap_or_default());
                shell.properties = project.properties();
                shell.ocp_version.clone_from(&project.version);
                (shell, Some(gap))
            }
        };
        Self {
            document: ClipDocument::new(project, playback_gap, &warnings),
            score: Some(score),
            source,
            warnings,
            structural_ranges: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn prepared_score(&self) -> &ast::Project {
        self.score
            .as_ref()
            .expect("the test needs a prepared playback score")
    }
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
                | "clip_set_clock_map"
                | "clip_edit_markers"
                | "clip_edit_sections"
                | "clip_edit_selection"
                | "clip_create"
                | "clip_label"
                | "clip_notes"
                | "clip_edit_output"
                | "clip_edit_mixer_node"
                | "clip_manage_bus"
                | "clip_edit_effect"
                | "clip_edit_preset"
                | "clip_macro_learn"
                | "clip_read_output_ports"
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
                | "clip_inspect_preset_replacement"
                | "clip_external_project_presets"
                | "clip_manage_preset"
                | "clip_add_instrument"
                | "clip_replace_preset"
                | "warm_open_synth_keyboard"
                | "open_synth_note_on"
                | "open_synth_note_off"
                | "preview_drum_pad"
                | "synth_waveform_preview"
                | "inspect_synth_fx_rack"
                | "save_patch_to_library"
                | "remove_library_patch"
                | "export_patch_bundle"
                | "import_patch_bundle"
                | "import_external_preset"
                | "preview_preset"
                | "audition_factory_patch"
                | "compare_factory_patches"
                | "switch_ab"
                | "save_device_preset"
                | "delete_device_preset"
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
                | "begin_audio_export"
                | "render_audio"
                | "clip_set_export_settings"
                | "midi_export_report"
                | "midi_export_write"
                | "render_stems"
                | "cancel_export"
                | "export_target_exists"
                | "export_capabilities"
                | "playthrough_capabilities"
                | "export_playthrough"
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
                | "set_clip_audition_focus"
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
