//! A clip workspace owns its source and identities. Only a checked, disposable
//! playback projection reaches the engine. History stores the typed document
//! alongside the exact source because parsing fresh text assigns fresh IDs.
use super::{AppStateInner, UndoEdit, UndoEntry, UndoStack, fresh_entry_id};
use oc_dsl::{
    ast,
    authored::{
        self,
        lowering::LowerError,
        validation::{Finding, Severity},
    },
    source_map::{ByteSpan, SourceLimits},
};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    time::SystemTime,
};

pub(crate) const SCORE_ONLY: &str =
    "This operation edits a score. Use a clip document edit instead.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipDocument {
    pub project: authored::Project,
    /// None means the engine can attempt preparation. Resource loading and
    /// rendering are separate checks and can still fail.
    pub playback_gap: Option<PlaybackGap>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub related: Vec<ByteSpan>,
    pub owner: Option<String>,
    pub hint: String,
}

impl Issue {
    pub fn refusal(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            span: None,
            related: vec![],
            owner: None,
            hint: String::new(),
        }
    }
}
impl From<authored::Diagnostic> for Issue {
    fn from(value: authored::Diagnostic) -> Self {
        Self {
            code: value.code(),
            message: value.to_string(),
            span: Some(value.span),
            related: vec![],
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
            related: value.related,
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
        let input = authored::parse_bytes(source.as_bytes(), Default::default())?;
        let report = authored::validation::diagnostics(&input);
        let mut warnings: Vec<_> = report
            .hints
            .iter()
            .map(|hint| Issue {
                code: hint.kind.authored_code(),
                message: hint.hint.clone(),
                hint: hint.hint.clone(),
                span: Some(hint.span),
                related: vec![],
                owner: None,
            })
            .collect();
        for finding in report.findings {
            if finding.severity() == Severity::Error {
                return Err(finding.into());
            }
            warnings.push(finding.into());
        }
        let project = input.project;
        Ok(Self::prepare(project, source, warnings))
    }

    pub fn from_project(project: authored::Project) -> Result<Self, Issue> {
        let source = authored::serialize_checked(&project)?;
        let candidate = Self::parse(source)?;
        if authored::serialize(&candidate.document.project) != candidate.source {
            return Err(Issue::refusal(
                "authored.roundtrip",
                "Cannot reopen this edit without changing the document",
            ));
        }
        Ok(Self::prepare(project, candidate.source, candidate.warnings))
    }

    fn prepare(project: authored::Project, source: String, warnings: Vec<Issue>) -> Self {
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
                (
                    crate::commands::new_project_document(project.name.clone().unwrap_or_default()),
                    Some(gap),
                )
            }
        };
        Self {
            document: ClipDocument {
                project,
                playback_gap,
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

fn decode(bytes: &[u8]) -> Result<Candidate, String> {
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
    let (project, source): (authored::Project, String) =
        serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
    let parsed = Candidate::parse(source).map_err(|e| e.message)?;
    if authored::serialize_checked(&project).map_err(|e| e.to_string())?
        != authored::serialize(&parsed.document.project)
    {
        return Err("Clip history source and document disagree".into());
    }
    Ok(Candidate::prepare(project, parsed.source, parsed.warnings))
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
    pub(crate) fn commit_clip(
        &mut self,
        next: Candidate,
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
            batch.clip_entry = Some(entry);
        } else {
            self.undo.push_clip_entry(entry);
        }
        self.install_clip(next);
        Ok(())
    }
    pub(super) fn install_clip(&mut self, next: Candidate) {
        self.authored = Some(next.document);
        self.project = next.score;
        self.dsl_source = next.source;
        self.resync_after_history();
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
                | "new_project_at"
                | "open_file"
                | "save_file"
                | "move_project"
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
                | "audio_file_preview"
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
