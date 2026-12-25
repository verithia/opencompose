//! External activity is host context, never an assistant reply or a human
//! prompt. Archive audio and append its references under the same store lock.
use super::{
    MessageKind, SessionMeta, Store, journal::TerminalLookup, message_meta, now, read_view,
    saved_message, turn_record, write_meta,
};
use crate::ai::host_notice::{ExternalCallEntry, ExternalSource, HostNotice, notice_row};
use serde_json::{Value, json};
use std::path::Path;

fn open_workspace_audio(
    workspace: &Path,
    candidate: &Path,
) -> Result<(std::path::PathBuf, std::fs::File), String> {
    use crate::project_ownership::{open_directory_handle, still_names_directory};

    let workspace_handle = open_directory_handle(workspace).ok_or("Workspace is unavailable")?;
    let canonical_ws = workspace
        .canonicalize()
        .map_err(|_| "Workspace is unavailable".to_owned())?;
    if candidate
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("Use a reference audio path inside the project workspace".into());
    }
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_ws.join(candidate)
    };
    let canonical = joined
        .canonicalize()
        .map_err(|_| "Reference audio file was not found".to_owned())?;
    if !canonical.starts_with(&canonical_ws) || !canonical.is_file() {
        return Err(
            "Reference audio path must be a regular file inside the project workspace".into(),
        );
    }
    let parent = canonical
        .parent()
        .ok_or("Reference audio parent is unavailable")?;
    let parent_handle =
        open_directory_handle(parent).ok_or("Reference audio parent is unavailable")?;
    let input = oc_audio::bounded_file::open_regular_no_follow(&canonical)
        .map_err(|_| "Could not open reference audio")?;
    if !still_names_directory(workspace, &workspace_handle)
        || !still_names_directory(parent, &parent_handle)
        || canonical.canonicalize().ok().as_ref() != Some(&canonical)
    {
        return Err("Reference audio path changed while opening".into());
    }
    Ok((canonical, input))
}

/// Maximum acknowledged external history IDs retained in `SessionMeta` before
/// the next panel turn advances `history_mark` and clears them.
const MAX_ACKNOWLEDGED_HISTORY_IDS: usize = 256;

fn retained_format(path: &Path, start_s: f64) -> Option<crate::commands::AuditionSpan> {
    let file = std::fs::File::open(path).ok()?;
    let info = oc_engine::audio_clip::probe_audio(path, file).ok()?;
    Some(crate::commands::AuditionSpan::new(
        info.sample_rate,
        info.channels,
        info.frames,
        start_s,
    ))
}

fn attach_result(root: &Path, result: &mut Value, row: &Value) {
    result["clip"] = row["media"][0].clone();
    let retained = row["source_render"]
        .as_str()
        .and_then(|path| crate::commands::saved_audition_render_path(root, Path::new(path)).ok());
    result["source_render_unavailable"] = json!(retained.is_none());
    result["source_render"] = if retained.is_some() {
        row["source_render"].clone()
    } else {
        Value::Null
    };
    result["source_render_format"] =
        json!(retained.and_then(|path| { retained_format(&path, result["start_s"].as_f64()?) }));
}

pub(crate) enum TerminalArchive {
    Recorded {
        rows: Vec<Value>,
        meta: Box<SessionMeta>,
    },
    AudioExpired,
    Unconfirmed,
}

impl Store {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_terminal_once(
        &self,
        session: &str,
        operation: &str,
        tools: &str,
        calls: &[ExternalCallEntry],
        revision: u64,
        history_id: Option<u64>,
        mut audition: Option<&mut Value>,
        recovery: bool,
    ) -> Result<TerminalArchive, String> {
        let _lock = self.mutation_lock()?;
        let (dir, mut meta) = self.find(session)?;
        if recovery {
            match super::journal::find_terminal_operation(&dir, operation)? {
                TerminalLookup::Recorded(row) => {
                    if let Some(result) = &mut audition {
                        let Some(clip_path) = row["media"][0]["path"].as_str() else {
                            return Ok(TerminalArchive::AudioExpired);
                        };
                        // Verify the archived audio clip is still present on
                        // disk before claiming recovery succeeded.
                        if crate::commands::read_saved_audition(&self.root, Path::new(clip_path))
                            .is_err()
                        {
                            return Ok(TerminalArchive::AudioExpired);
                        }
                        attach_result(&self.root, result, &row);
                    }
                    return Ok(TerminalArchive::Recorded {
                        rows: vec![row],
                        meta: Box::new(meta),
                    });
                }
                TerminalLookup::Unconfirmed => return Ok(TerminalArchive::Unconfirmed),
                // Only a live render handoff can reconstruct the audio.
                TerminalLookup::Missing if audition.is_some() => {
                    return Ok(TerminalArchive::AudioExpired);
                }
                TerminalLookup::Missing => {}
            }
        }
        let (mut view, _) = read_view(&dir)?;
        // Resolve a panel round interrupted before the terminal took its
        // claim. Only dispatched calls can have an unknown outcome.
        let mut rows = super::close_unanswered_round(&dir, &mut view, &[]);
        let closed = !rows.is_empty();
        super::turns::check_pairing(&view).map_err(|error| format!("sessions: {error}"))?;
        let text = format!("External terminal activity at revision {revision}: {tools}.");
        let mut row = if !calls.is_empty() && audition.is_none() {
            notice_row(&HostNotice::ExternalActivity {
                source: ExternalSource::Terminal,
                operation: operation.to_owned(),
                revision,
                calls: calls.to_vec(),
            })
        } else {
            json!({"role":"user","message_meta":message_meta(MessageKind::HostNotice),"content":text})
        };
        if let Some(result) = audition {
            row = crate::ai::agent_loop::wire::delivered_audio(result, false)
                .ok_or("Missing audio")?;
            row["content"] = json!(format!(
                "{text} Rendered {} to {} seconds for the external client.",
                result["start_s"], result["end_s"]
            ));
            super::audition_archive::persist_terminal_audition(
                &self.root,
                &mut row,
                result,
                &crate::gui_settings::load().session_audio,
            )?;
            let object = result.as_object_mut().ok_or("Missing render")?;
            object.remove("path");
            object.remove("source_render");
            object.remove("source_render_unavailable");
            object
                .get_mut("audio")
                .and_then(Value::as_object_mut)
                .ok_or("Missing audio")?
                .remove("base64");
            attach_result(&self.root, result, &row);
        }
        row["terminal_operation"] = json!(operation);
        let saved = saved_message(&row).ok_or("Invalid activity")?;
        view.push(saved.clone());
        rows.push(saved);
        super::turns::check_pairing(&view).map_err(|error| format!("sessions: {error}"))?;
        let stamp = now();
        let written = self.append(&dir, &[turn_record(&stamp, rows.clone())])?;
        if closed {
            super::turns::spend_started(&dir, &Default::default());
        }
        if let Some(entry_id) = history_id
            && !meta.acknowledged_history_ids.contains(&entry_id)
        {
            meta.acknowledged_history_ids.push(entry_id);
            if meta.acknowledged_history_ids.len() > MAX_ACKNOWLEDGED_HISTORY_IDS {
                let overflow = meta.acknowledged_history_ids.len() - MAX_ACKNOWLEDGED_HISTORY_IDS;
                meta.acknowledged_history_ids.drain(..overflow);
            }
        }
        meta.tokens = written.kept_tokens(&view);
        meta.updated = self.recency_stamp();
        write_meta(&dir, &meta)?;
        Ok(TerminalArchive::Recorded {
            rows,
            meta: Box::new(meta),
        })
    }

    fn terminal_rows(
        &self,
        session: &str,
        mut matches: impl FnMut(&Value) -> bool,
    ) -> Result<(), String> {
        if self.view(session)?.iter().any(&mut matches)
            || self.original(session)?.0.iter().any(matches)
        {
            return Ok(());
        }
        Err("Missing retained audition".into())
    }

    /// Restrict analysis to retained archive references. Accept the canonical
    /// path returned by artifact and the original spelling in the receipt.
    pub(crate) fn terminal_render(
        &self,
        session: &str,
        path: &str,
    ) -> Result<std::path::PathBuf, String> {
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err("Missing path".into());
        }
        let mut found = None;
        self.terminal_rows(session, |row| {
            let Some(saved) = super::audition_render_reference(row).map(Path::new) else {
                return false;
            };
            if saved.file_name() != path.file_name() {
                return false;
            }
            let Ok(checked) = crate::commands::saved_audition_render_path(&self.root, saved) else {
                return false;
            };
            if saved != path && checked != path {
                return false;
            }
            found = Some(checked);
            true
        })?;
        found.ok_or_else(|| "Missing render".into())
    }

    /// Import a workspace-contained audio file into this conversation's
    /// retained audio archive so `audio_analyze`, `audio_compare`,
    /// `analyze_notes`, `audio_clip_transients`, and `audition_clip_source`
    /// can read it safely without exposing arbitrary filesystem paths.
    pub(crate) fn attach_reference_audio(
        &self,
        session: &str,
        workspace: &Path,
        raw_path: &str,
    ) -> Result<Value, String> {
        let _lock = self.mutation_lock()?;
        let (dir, mut meta) = self.find(session)?;
        let (canonical, input) = open_workspace_audio(workspace, Path::new(raw_path))?;
        let mut sweep = super::audition_archive::ArchiveSweep::new(&self.root);
        let (retained, span) = sweep.attach_reference(&canonical, input)?;
        let sample_rate = span.sample_rate;
        let retained_str = retained.display().to_string();
        let file_name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("reference");
        let (mut view, _) = read_view(&dir)?;
        let row = json!({
            "role": "user",
            "message_meta": message_meta(MessageKind::HostNotice),
            "content": format!("Attached workspace reference audio '{file_name}' ({sample_rate} Hz)."),
            "source_render": retained_str,
        });
        let saved = saved_message(&row).ok_or("Invalid reference notice")?;
        view.push(saved.clone());
        let stamp = now();
        let written = self.append(&dir, &[turn_record(&stamp, vec![saved])])?;
        meta.tokens = written.kept_tokens(&view);
        meta.updated = self.recency_stamp();
        write_meta(&dir, &meta)?;
        Ok(json!({
            "ok": true,
            "source_render": retained_str,
            "file_name": file_name,
            "duration_s": span.duration_s,
            "sample_rate": sample_rate,
            "channels": span.channels,
            "source_render_format": span,
        }))
    }

    /// Accept only the manifest fingerprint produced by this dispatch. The
    /// workspace is mutable, so no path or clock supplied by a caller suffices.
    pub(crate) fn retain_render_set(
        &self,
        session: &str,
        workspace: &Path,
        mix: &Path,
        manifest_sha256: &str,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Value, String> {
        use crate::render_clock::{self, RenderTap};
        use std::sync::atomic::Ordering;
        // Bound the receipt and history independently of the WAV budget.
        const SOURCE_LIMIT: usize = 16;
        let manifest_path = render_clock::manifest_path(mix);
        let parent = mix.parent().ok_or("Missing capture directory")?;
        if !parent.starts_with(workspace) || parent.canonicalize().ok().as_deref() != Some(parent) {
            return Err("Capture directory changed".into());
        }
        let manifest = render_clock::read_manifest(&manifest_path, manifest_sha256)?;
        let (masters, rows): (Vec<_>, Vec<_>) = manifest
            .artifacts
            .iter()
            .filter(|entry| entry.file.is_some())
            .partition(|entry| entry.source.tap == RenderTap::MasterOutput);
        let [master] = masters.as_slice() else {
            return Err("Missing unique master capture".into());
        };
        let _lock = self.mutation_lock()?;
        let (dir, mut meta) = self.find(session)?;
        let mut sweep = super::audition_archive::ArchiveSweep::new(&self.root);
        let mut notices = Vec::new();
        let mut sources = Vec::new();
        let mut result = json!({});
        let mut limited = rows.len() > SOURCE_LIMIT;
        let mut total = 0u64;
        for entry in std::iter::once(*master).chain(rows.into_iter().take(SOURCE_LIMIT)) {
            if cancel.load(Ordering::Acquire) {
                return Err("Cancelled".into());
            }
            let name = entry.file.as_deref().ok_or("Missing capture file")?;
            if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name)) {
                return Err("Invalid capture file".into());
            }
            let path = parent.join(name);
            let is_mix = entry.source.tap == RenderTap::MasterOutput;
            if is_mix != (path == mix) {
                return Err("Capture does not match the requested mix".into());
            }
            let clock = manifest.clock_for(entry).ok_or("Missing capture digest")?;
            total = total.saturating_add(clock.encoded_bytes);
            if !is_mix && total > super::audition_archive::AUDITION_ARCHIVE_BUDGET {
                limited = true;
                break;
            }
            let (canonical, input) = open_workspace_audio(workspace, &path)?;
            if canonical != path {
                return Err("Capture path changed".into());
            }
            let retained = match sweep.retain_capture(input, &clock) {
                Ok(path) => path,
                Err(_) if !is_mix => {
                    limited = true;
                    break;
                }
                Err(error) => return Err(error),
            };
            let row = json!({
                "role":"user", "message_meta":message_meta(MessageKind::HostNotice),
                "content": format!("Retained synchronized render '{name}'."),
                "source_render":retained,
            });
            notices.push(saved_message(&row).ok_or("Invalid render notice")?);
            if is_mix {
                result["source_render"] = json!(retained);
                result["source_render_format"] = json!(retained_format(
                    &retained,
                    clock.context.realized.start_frame as f64
                        / f64::from(clock.context.sample_rate)
                ));
            } else {
                sources.push(json!({"track_index":entry.source.track_index,
                    "owner_id":entry.source.owner_id,"source_render":retained}));
            }
        }
        let (mut view, _) = read_view(&dir)?;
        view.extend_from_slice(&notices);
        let written = self.append(&dir, &[turn_record(&now(), notices)])?;
        meta.tokens = written.kept_tokens(&view);
        meta.updated = self.recency_stamp();
        write_meta(&dir, &meta)?;
        result["retained_sources"] = Value::Array(sources);
        result["retention_limited"] = json!(limited);
        Ok(result)
    }

    /// Resolve only a retained descriptor. A receipt cannot turn an arbitrary
    /// path into a file read, even if someone changes the saved JSON.
    pub(crate) fn terminal_artifact(&self, session: &str, result: &Value) -> Result<Value, String> {
        let path = result["clip"]["path"].as_str().ok_or("No clip")?;
        self.terminal_rows(session, |row| {
            super::is_audition(row)
                && row["media"][0] == result["clip"]
                && (result["source_render"].is_null()
                    || row["source_render"] == result["source_render"])
        })?;
        let preview = crate::commands::read_saved_audition(&self.root, Path::new(path))?;
        let render = result["source_render"].as_str().and_then(|path| {
            crate::commands::saved_audition_render_path(&self.root, Path::new(path)).ok()
        });
        let source_render_format = render.as_deref().and_then(|path| {
            result.get("source_render_format").cloned().or_else(|| {
                retained_format(path, result["start_s"].as_f64()?)
                    .and_then(|format| serde_json::to_value(format).ok())
            })
        });
        Ok(
            json!({"ok":true,"audio":preview,"source_render":render,"clip":result["clip"],
            "source_render_unavailable":render.is_none(),
            "start_s":result["start_s"],"end_s":result["end_s"],"truncated":result["truncated"],
            "next_start_s":result["next_start_s"],
            "full_render_frames":result["full_render_frames"],
            "full_render_format":result["full_render_format"],
            "inline_audio_format":result["inline_audio_format"],
            "source_render_format":source_render_format}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::sessions::{MESSAGES_FILE, journal::RecordKind};
    use std::io::Write;

    #[test]
    fn terminal_archive_retry_preserves_valid_eof_and_recovers_from_a_torn_tail() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Terminal"), None).unwrap().id;
        let (dir, _) = store.find(&id).unwrap();
        let path = dir.join(MESSAGES_FILE);
        let earlier = "a".repeat(64);
        let resumed = "b".repeat(64);
        let torn = "c".repeat(64);

        store
            .record_terminal_once(&id, &earlier, "project_edit", &[], 1, None, None, false)
            .unwrap();
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, original.strip_suffix(b"\n").unwrap()).unwrap();
        assert!(matches!(
            store.record_terminal_once(&id, &resumed, "project_edit", &[], 2, None, None, true),
            Ok(TerminalArchive::Recorded { .. })
        ));

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        write!(file, "{{\"terminal_operation\":\"{torn}\",").unwrap();
        drop(file);
        for _ in 0..2 {
            assert!(matches!(
                store.record_terminal_once(&id, &torn, "project_edit", &[], 3, None, None, true),
                Ok(TerminalArchive::Recorded { .. })
            ));
        }
        let rows = store.view(&id).unwrap();
        let operations: Vec<_> = rows
            .iter()
            .map(|row| row["terminal_operation"].as_str().unwrap())
            .collect();
        assert_eq!(
            operations,
            [earlier.as_str(), resumed.as_str(), torn.as_str()]
        );
    }

    #[test]
    fn terminal_archive_retry_preserves_cleared_history() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Terminal"), None).unwrap().id;
        let (dir, _) = store.find(&id).unwrap();
        let cleared = "a".repeat(64);
        let retained = "b".repeat(64);
        store
            .record_terminal_once(&id, &cleared, "project_edit", &[], 1, None, None, false)
            .unwrap();
        let compaction = |stamp| {
            let mut record = turn_record(stamp, Vec::new());
            record.kind = RecordKind::Compaction;
            record
        };
        let _outcome = store
            .append(&dir, &[compaction("1"), compaction("2"), compaction("3")])
            .unwrap();
        let cleared_report = store.clear_old_history_guarded(&id, &|| Ok(())).unwrap();
        assert!(cleared_report.dropped_records > 0);
        store
            .record_terminal_once(&id, &retained, "project_edit", &[], 2, None, None, false)
            .unwrap();

        let before = std::fs::read(dir.join(MESSAGES_FILE)).unwrap();
        assert!(matches!(
            store.record_terminal_once(&id, &cleared, "project_edit", &[], 1, None, None, true),
            Ok(TerminalArchive::Unconfirmed)
        ));
        assert!(matches!(
            store.record_terminal_once(&id, &retained, "project_edit", &[], 2, None, None, true),
            Ok(TerminalArchive::Recorded { .. })
        ));
        assert_eq!(std::fs::read(dir.join(MESSAGES_FILE)).unwrap(), before);
        let rows = store.view(&id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["terminal_operation"], retained);
    }

    #[test]
    fn store_prune_skips_same_process_and_foreign_locked_sessions() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Store::new(root.path().join("sessions"));

        // Create two oldest sessions and lock them: one via same-process
        // acquire_lock, one via an independent cleanup lock (simulating a
        // foreign holder).
        let locked_same = store
            .create(Some(&workspace), None, Some("SameProc"), None)
            .unwrap()
            .id;
        let locked_foreign = store
            .create(Some(&workspace), None, Some("Foreign"), None)
            .unwrap()
            .id;
        let _same_guard = store.acquire_lock(&locked_same).unwrap();
        let _foreign_guard =
            crate::process_lock::SessionCleanupLock::for_path(&store.lock_path(&locked_foreign))
                .expect("foreign lock");

        // Create enough additional unlocked sessions to exceed MAX_PER_WORKSPACE (32).
        let mut unlocked = Vec::new();
        for i in 0..34 {
            let meta = store
                .create(Some(&workspace), None, Some(&format!("S{i}")), None)
                .unwrap();
            unlocked.push(meta.id);
        }

        // Both locked oldest sessions must still exist untouched.
        assert!(store.find(&locked_same).is_ok());
        assert!(store.find(&locked_foreign).is_ok());
        // The oldest unlocked sessions were pruned instead.
        assert!(store.find(&unlocked[0]).is_err());
        assert!(store.find(&unlocked[1]).is_err());
        // The newest unlocked session survives.
        assert!(store.find(unlocked.last().unwrap()).is_ok());
    }

    #[test]
    fn unseen_human_edits_survive_archived_external_terminal_edits() {
        use crate::edit_history::{Author, act_as};
        use crate::state::{UndoEdit, UndoScope, UndoStack};

        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("History"), None).unwrap().id;

        let mut undo = UndoStack::new();
        let mut project = oc_dsl::parse("@project\n  tempo: 120\n").unwrap();
        let before = project.clone();
        project.properties.tempo = 122.0;
        {
            let _acting = act_as(Author::Person);
            undo.push(
                before,
                &project,
                UndoEdit::new("human seed", UndoScope::Transport),
            )
            .unwrap();
        }
        let mark = undo.mark();

        // Human makes an unseen edit after the mark.
        let before = project.clone();
        project.properties.tempo = 124.0;
        {
            let _acting = act_as(Author::Person);
            undo.push(
                before,
                &project,
                UndoEdit::new("human edit", UndoScope::Transport),
            )
            .unwrap();
        }
        // External terminal agent makes an edit after the human edit.
        let before = project.clone();
        project.properties.tempo = 126.0;
        {
            let _acting = act_as(Author::Client {
                owner: crate::state::terminal_owner(&id),
            });
            undo.push(
                before,
                &project,
                UndoEdit::new("terminal edit", UndoScope::Transport),
            )
            .unwrap();
        }
        let terminal_entry_id = undo.mark().at.unwrap();

        let op = "d".repeat(64);
        let call = ExternalCallEntry {
            tool: "project_edit".into(),
            args_preview: Some("{\"path\":\"project\"}".into()),
            ok: true,
            error_code: None,
            error_message: None,
            result_preview: None,
            result_sha: None,
            warnings: 0,
            changed: true,
        };
        let archived = store
            .record_terminal_once(
                &id,
                &op,
                "project_edit",
                &[call],
                3,
                Some(terminal_entry_id),
                None,
                false,
            )
            .unwrap();
        let TerminalArchive::Recorded { meta, .. } = archived else {
            panic!("expected recorded");
        };
        assert_eq!(meta.history_mark, None, "must not advance history_mark");
        assert_eq!(meta.acknowledged_history_ids, vec![terminal_entry_id]);

        // Unseen human edit is preserved; archived external edit is suppressed.
        let report = undo
            .since_excluding(
                &mark,
                &id,
                &project.properties,
                &meta.acknowledged_history_ids,
            )
            .expect("human edit must still be reported");
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].author, Author::Person);
    }

    #[test]
    fn recovery_returns_audio_expired_when_archived_clip_file_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Audio"), None).unwrap().id;
        let op = "e".repeat(64);

        // Minimal valid WAV bytes encoded as base64.
        let wav = vec![0u8; 64];
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &wav);
        let mut result = json!({
            "start_s": 0.0,
            "end_s": 1.0,
            "truncated": false,
            "audio": {
                "format": "wav",
                "base64": b64,
                "duration_s": 1.0,
                "sample_rate": 44100,
                "channels": 2,
                "peak_db": -6.0,
                "rms_db": -12.0,
                "clipped": false
            }
        });
        let archived = store
            .record_terminal_once(
                &id,
                &op,
                "audition_range",
                &[],
                1,
                None,
                Some(&mut result),
                false,
            )
            .unwrap();
        assert!(matches!(archived, TerminalArchive::Recorded { .. }));

        // Delete the archived clip file on disk, then attempt recovery.
        let clip_rel = result["clip"]["path"].as_str().unwrap();
        let clip_abs = store.root.join(clip_rel);
        assert!(clip_abs.exists());
        std::fs::remove_file(&clip_abs).unwrap();

        let mut retry_result = json!({ "start_s": 0.0, "end_s": 1.0 });
        let recovered = store
            .record_terminal_once(
                &id,
                &op,
                "audition_range",
                &[],
                1,
                None,
                Some(&mut retry_result),
                true,
            )
            .unwrap();
        assert!(matches!(recovered, TerminalArchive::AudioExpired));
    }
}
