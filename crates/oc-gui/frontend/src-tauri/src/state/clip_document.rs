//! A clip workspace owns its source and identities. Only a checked, disposable
//! playback projection reaches the engine. History stores the typed document
//! alongside the exact source because parsing fresh text assigns fresh IDs.
use super::{AppStateInner, UndoEdit, UndoEntry, UndoStack, fresh_entry_id};
use crate::commands::DocumentBase;
use oc_dsl::{
    ast,
    authored::{
        self,
        lowering::LowerError,
        validation::{Capabilities, Finding, Severity},
    },
    source_map::{ByteSpan, SourceLimits},
};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::SystemTime,
};

pub(crate) const SCORE_ONLY: &str =
    "This operation edits a score. Use a clip document edit instead.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipDocument {
    pub project: authored::Project,
    #[serde(skip)]
    pub(crate) inspection_targets: crate::agent_tools::clips::TargetIndex,
    /// None means the engine can attempt preparation. Resource loading and
    /// rendering are separate checks and can still fail.
    pub playback_gap: Option<PlaybackGap>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dormant_hosted_automation: Vec<authored::ClipId>,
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
    pending: usize,
    overlapped: bool,
}

impl SavedClip {
    pub(crate) fn replace(&mut self, file: Option<(PathBuf, String)>) {
        if self.pending != 0 {
            self.overlapped = true;
        }
        self.file = file;
    }

    pub(crate) fn renamed(&mut self, from: &Path, to: &Path, digest: Option<&str>) {
        // A same-directory rename moves the saved file, not any later edits.
        let prior = self
            .file
            .take()
            .filter(|(path, hash)| path == from && Some(hash.as_str()) == digest);
        self.replace(prior.map(|(_, hash)| (to.to_owned(), hash)));
    }

    // The exit writer releases the document mutex around disk I/O. A save,
    // open or second writer can win in either order. Never use completion
    // order as evidence of which bytes ultimately reached the file.
    pub(crate) fn start_write(&mut self) {
        self.overlapped = self.pending != 0;
        self.pending += 1;
    }

    pub(crate) fn finish_write(&mut self, file: Option<(PathBuf, String)>) {
        self.pending -= 1;
        if self.overlapped {
            self.file = None;
        } else if file.is_some() {
            self.file = file;
        }
    }

    fn matches(&self, path: Option<&Path>, text: &str) -> bool {
        let Some((saved, hash)) = &self.file else {
            return false;
        };
        // Only returning to the saved content can require a disk read.
        // A missing, redirected or externally replaced file is not evidence
        // that it is safe to close the restored document without saving.
        self.pending == 0
            && Some(saved.as_path()) == path
            && crate::project_data::content_sha256_bytes(text.as_bytes()).as_ref() == Some(hash)
            && saved
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == text.len() as u64)
            && crate::project_data::content_sha256(saved).as_ref() == Some(hash)
    }
}

impl ClipDocument {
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
    pub source: String,
    pub warnings: Vec<Issue>,
}

impl Candidate {
    pub fn parse(source: String) -> Result<Self, Issue> {
        let (project, warnings) = Self::read(&source)?;
        Ok(Self::prepare(project, source, warnings))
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

    fn read(source: &str) -> Result<(authored::Project, Vec<Issue>), Issue> {
        let input = authored::parse_bytes(source.as_bytes(), Default::default())
            .map_err(|error| Issue::from(error).located(source))?;
        let report = authored::validation::diagnostics(&input);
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
        Ok((input.project, warnings))
    }

    pub(crate) fn parse_edit(source: String, previous: &authored::Project) -> Result<Self, Issue> {
        Self::parse_edit_with_anchor(source, previous, None)
    }

    pub(crate) fn parse_edit_with_anchor(
        source: String,
        previous: &authored::Project,
        anchor: Option<authored::IdentityAnchor>,
    ) -> Result<Self, Issue> {
        let (parsed, warnings) = Self::read(&source)?;
        let project = authored::reconcile_identity_with_anchor(previous, &parsed, anchor)
            .map_err(|error| Issue::refusal("authored.identity", error.to_string()))?;
        Ok(Self::prepare(project, source, warnings))
    }

    pub fn from_project(project: authored::Project) -> Result<Self, Issue> {
        Self::from_edit(project, Ok)
    }

    /// Accept an editor's source-preserving change only if reopening produces
    /// the same canonical document as the typed edit with its session IDs.
    pub(crate) fn from_edit(
        project: authored::Project,
        edit: impl FnOnce(String) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let canonical = authored::serialize_checked(&project)?;
        Self::from_checked_edit(project, &canonical, |text| edit(text.to_owned()))
    }

    pub(crate) fn from_preview(
        preview: authored::ops::CheckedPreview,
        edit: impl FnOnce(&str) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let (project, canonical) = preview.into_parts();
        Self::from_checked_edit(project, &canonical, edit)
    }

    fn from_checked_edit(
        project: authored::Project,
        canonical: &str,
        edit: impl FnOnce(&str) -> Result<String, Issue>,
    ) -> Result<Self, Issue> {
        let source = edit(canonical)?;
        let (parsed, warnings) = Self::read(&source)?;
        if authored::serialize(&parsed) != canonical {
            return Err(Issue::refusal(
                "authored.roundtrip",
                "Cannot reopen this edit without changing the document",
            ));
        }
        Ok(Self::prepare(project, source, warnings))
    }

    fn prepare(mut project: authored::Project, source: String, warnings: Vec<Issue>) -> Self {
        if let Ok(high_water) = project.checked_last_id() {
            project.identity_high_water = high_water;
        }
        let dormant: std::collections::HashSet<_> = warnings
            .iter()
            .filter(|issue| issue.code == "authored.hosted_receiver_changed")
            .filter_map(|issue| issue.owner.as_deref())
            .collect();
        let dormant_hosted_automation = project
            .definitions()
            .filter(|clip| dormant.contains(clip.name.as_str()))
            .map(|clip| clip.id)
            .collect();
        let (score, playback_gap) = match project.lower() {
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
                inspection_targets: crate::agent_tools::clips::TargetIndex::new(&project),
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

const HEADER: &[u8] = b"OC-CLIP\x01";

fn encode(project: &authored::Project, source: &str) -> Result<Vec<u8>, String> {
    let mut output = flate2::write::ZlibEncoder::new(HEADER.to_vec(), flate2::Compression::fast());
    let bytes = serde_json::to_vec(&(project, source)).map_err(|e| e.to_string())?;
    let limits = SourceLimits::default().document;
    if bytes.len() > limits.max_decoded_bytes {
        return Err("Clip history entry exceeds the document limit".into());
    }
    output.write_all(&bytes).map_err(|e| e.to_string())?;
    let result = output.finish().map_err(|e| e.to_string())?;
    if result.len() > limits.max_encoded_bytes {
        return Err("Compressed history entry exceeds the document limit".into());
    }
    Ok(result)
}

pub(super) const HEAD_PREFIX: &str = "oc-clip-history-v1:";
pub(super) fn encode_head(doc: &ClipDocument, source: &str) -> Result<String, String> {
    use base64::Engine;
    let data = encode(&doc.project, source)?;
    Ok(format!(
        "{HEAD_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}

pub(super) fn decode_head(head: &str) -> Result<Candidate, String> {
    use base64::Engine;
    let raw = head
        .strip_prefix(HEAD_PREFIX)
        .ok_or("Incompatible history")?;
    if raw.len() > SourceLimits::default().document.max_encoded_bytes * 2 {
        return Err("Clip history exceeds size limit".into());
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|error| error.to_string())?;
    decode(&data)
}

fn decode_payload<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let limits = SourceLimits::default().document;
    let data = bytes
        .strip_prefix(HEADER)
        .ok_or("Expected a clip history entry")?;
    if bytes.len() > limits.max_encoded_bytes {
        return Err("Clip history entry is too large".into());
    }
    let mut plain = vec![];
    flate2::read::ZlibDecoder::new(data)
        .take(limits.max_decoded_bytes as u64 + 1)
        .read_to_end(&mut plain)
        .map_err(|e| e.to_string())?;
    if plain.len() > limits.max_decoded_bytes {
        return Err("Clip history entry is too large".into());
    }
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

fn decode(bytes: &[u8]) -> Result<Candidate, String> {
    let (project, source): (authored::Project, String) = decode_payload(bytes)?;
    let (parsed, warnings) = Candidate::read(&source).map_err(|e| e.message)?;
    if authored::serialize_checked(&project).map_err(|e| e.to_string())?
        != authored::serialize(&parsed)
    {
        return Err("Clip history source and document disagree".into());
    }
    Ok(Candidate::prepare(project, source, warnings))
}

pub(super) fn entry_changes(forward: &[u8], inverse: &[u8]) -> Option<oc_dsl::change::ChangeSet> {
    if !forward.starts_with(HEADER) {
        return None;
    }
    // A description only reads the stored edit. Installing a history entry
    // still checks the parallel source and prepares the restored project.
    type Description = (authored::Project, serde::de::IgnoredAny);
    let (after, _): Description = decode_payload(forward).ok()?;
    let (before, _): Description = decode_payload(inverse).ok()?;
    Some(changes(&before, &after))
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

impl UndoStack {
    pub(super) fn clip_entry(
        &self,
        before: (&ClipDocument, &str),
        after: (&ClipDocument, &str),
        edit: UndoEdit,
    ) -> Result<UndoEntry, String> {
        #[cfg(test)]
        if self.fail_encode {
            return Err("History encoding failed".into());
        }
        let forward = encode(&after.0.project, after.1)?;
        let inverse = encode(&before.0.project, before.1)?;
        Ok(UndoEntry {
            id: fresh_entry_id(),
            author: edit.author.unwrap_or_else(crate::edit_history::acting),
            cause: edit.cause,
            forward,
            inverse,
            tag: edit.tag,
            scopes: edit.scopes,
            timestamp: SystemTime::now(),
        })
    }

    pub(super) fn push_clip_entry(&mut self, entry: UndoEntry) {
        self.invalidate_gestures();
        self.merge_base = None;
        self.undo.push(entry);
        self.cap_unjournaled();
        self.drop_redo();
    }

    pub(crate) fn clip_predecessor(&self) -> Option<Vec<u8>> {
        self.undo.last().map(|entry| entry.inverse.clone())
    }

    pub(super) fn clip_head(&self) -> Result<Option<Candidate>, String> {
        self.undo
            .last()
            .or_else(|| self.redo.last())
            .map(|entry| decode(&entry.forward))
            .transpose()
    }

    fn clip_level(&mut self, level: usize) -> Result<Candidate, String> {
        if level > self.total_levels() || level == self.applied_level() {
            return Err("No such history step".into());
        }
        let end = self.below + self.undo.len() + self.redo.len();
        if level < self.below || level > end {
            if self.is_dirty() {
                return Err("History is not synchronized".into());
            }
            let journal = self.journal.as_ref().ok_or("No history journal")?;
            let index = level.saturating_sub(1);
            let row = journal
                .read_range(index..index + 1)
                .map_err(|e| e.to_string())?
                .pop()
                .ok_or("Missing history entry")?;
            let candidate = decode(if level == 0 {
                &row.inverse
            } else {
                &row.forward
            })?;
            self.reload_window(level).map_err(|e| e.to_string())?;
            self.dirty = true;
            return Ok(candidate);
        }
        let local = level - self.below;
        let entry = if local < self.undo.len() {
            &self.undo[local]
        } else {
            &self.redo[self.redo.len() - (local - self.undo.len())]
        };
        let candidate = decode(&entry.inverse)?;
        self.move_cursor(local);
        Ok(candidate)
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
    ) -> Result<(), Issue> {
        let current = self
            .authored
            .as_ref()
            .ok_or_else(|| Issue::refusal("clip.publication", "Expected a clip document"))?;
        if let Some(gap) = &next.document.playback_gap
            && !current
                .playback_gap
                .as_ref()
                .is_some_and(|old| same_gap(old, gap))
        {
            return Err(Issue::refusal("clip.playback", gap.message.clone()));
        }
        oc_engine::stretch::check_transposition_changes(
            &self.project,
            &next.score,
            self.audio.sample_rate,
        )
        .map_err(|message| Issue::refusal("clip.playback", message))?;
        self.commit_clip(next, edit, expected, owner)
            .map_err(|message| Issue::refusal("clip.publication", message))
    }

    pub(crate) fn commit_clip(
        &mut self,
        mut next: Candidate,
        edit: UndoEdit,
        expected: u64,
        owner: Option<&str>,
    ) -> Result<(), String> {
        self.refuse_in_preview()?;
        let current = self.authored.as_ref().ok_or("Expected a clip document")?;
        if expected != self.revision {
            return Err("Document revision changed".into());
        }
        if let Some(batch) = &self.transaction
            && Some(batch.owner.as_str()) != owner
        {
            return Err("Another editor owns the active transaction".into());
        }
        if self.dsl_source == next.source {
            return Ok(());
        }
        // Comments and formatting never replace the established identities.
        if authored::serialize(&current.project) == authored::serialize(&next.document.project) {
            next.document = current.clone();
            next.score = self.project.clone();
        }
        next.document.project.identity_high_water = next
            .document
            .project
            .identity_high_water
            .max(current.project.identity_high_water);
        let before = match &self.transaction {
            Some(batch) => (
                batch.authored.as_ref().ok_or("Workspace changed")?,
                batch.dsl_source.as_str(),
            ),
            None => (current, self.dsl_source.as_str()),
        };
        // Encode both sides first. Even inside a turn the latest candidate
        // always has a complete, publishable undo entry.
        let entry = self
            .undo
            .clip_entry(before, (&next.document, &next.source), edit)?;
        if let Some(batch) = &mut self.transaction {
            let step = batch.clip_entry.as_ref().map_or_else(
                || entry.inverse.clone(),
                |previous| previous.forward.clone(),
            );
            let budget = SourceLimits::default().document.max_decoded_bytes;
            if step.len() + batch.clip_steps.iter().map(Vec::len).sum::<usize>() > budget {
                return Err("Finish this transaction before making more edits.".into());
            }
            batch.clip_steps.push(step);
            batch.clip_entry = Some(entry);
        } else {
            self.undo.push_clip_entry(entry);
        }
        self.install_clip(next);
        Ok(())
    }
    pub(super) fn undo_clip_step(&mut self) -> Result<String, String> {
        let batch = self.transaction.as_mut().ok_or("no active transaction")?;
        let previous = batch.clip_steps.last();
        let index = self.undo.undo.len().checked_sub(batch.clip_undos + 1);
        let base = index.and_then(|index| self.undo.undo.get(index));
        let bytes = previous
            .or_else(|| base.map(|entry| &entry.inverse))
            .ok_or("Nothing to undo")?;
        let candidate = decode(bytes)?;
        let entry = self.undo.clip_entry(
            (
                batch.authored.as_ref().ok_or("Workspace changed")?,
                &batch.dsl_source,
            ),
            (&candidate.document, &candidate.source),
            UndoEdit::new(batch.label.clone(), super::UndoScope::Project)
                .by(crate::edit_history::Author::from_caller(&batch.owner)),
        )?;
        if batch.clip_steps.pop().is_none() {
            batch.clip_undos += 1;
        }
        batch.clip_entry = Some(entry);
        let label = batch.label.clone();
        self.install_clip(candidate);
        Ok(label)
    }

    pub(super) fn install_clip(&mut self, next: Candidate) {
        let high_water = self
            .authored
            .as_ref()
            .map_or(0, |previous| previous.project.identity_high_water)
            .max(next.document.project.identity_high_water);
        // An inverse proposal and an undo can both return to the base. Preserve
        // its identities and leave earlier provisional steps available to undo.
        if let Some(batch) = &mut self.transaction
            && next.source == batch.dsl_source
        {
            self.authored = batch.authored.clone();
            self.project = batch.project.clone();
            batch.clip_entry = None;
        } else {
            self.authored = Some(next.document);
            self.project = next.score;
        }
        if let Some(document) = &mut self.authored {
            document.project.identity_high_water = high_water;
        }
        self.dsl_source = next.source;
        self.resync_after_history();
        if let Some(batch) = &mut self.transaction
            && batch.clip_entry.is_none()
        {
            batch.changed = false;
            self.dirty = batch.dirty;
        }
    }
    pub(super) fn restore_clip_level(&mut self, level: usize) -> Result<(), String> {
        if self.transaction.is_some() {
            return Err("Finish the clip transaction before moving history".into());
        }
        if level == self.undo.applied_level() {
            return Ok(());
        }
        let candidate = self.undo.clip_level(level)?;
        self.install_clip(candidate);
        // Only committed history restores may clear the edit's dirty flag.
        // Transactions, recovery and discard have their own policy.
        self.dirty = !self
            .saved_clip
            .matches(self.file_path.as_deref(), &self.dsl_source);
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
