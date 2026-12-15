//! External activity is host context, never an assistant reply or a human
//! prompt. Archive audio and append its references under the same store lock.
use super::{
    MessageKind, Store, message_meta, now, read_view, saved_message, turn_record, write_meta,
};
use serde_json::{Value, json};
use std::path::Path;

fn attach_result(result: &mut Value, row: &Value) {
    result["clip"] = row["media"][0].clone();
    result["source_render"] = row["source_render"].clone();
    result["source_render_unavailable"] = json!(!row["source_render"].is_string());
}

pub(crate) enum TerminalArchive {
    Recorded,
    AudioExpired,
}

impl Store {
    pub(crate) fn record_terminal_once(
        &self,
        session: &str,
        operation: &str,
        tools: &str,
        revision: u64,
        mut audition: Option<&mut Value>,
        recovery: bool,
    ) -> Result<TerminalArchive, String> {
        let _lock = self.mutation_lock()?;
        let (dir, mut meta) = self.find(session)?;
        let (mut view, _) = read_view(&dir)?;
        if recovery {
            let previous = |row: &Value| row["terminal_operation"] == operation;
            let row = match view.iter().find(|row| previous(row)) {
                Some(row) => Some(row.clone()),
                None => super::journal::read_original(&dir)?
                    .0
                    .into_iter()
                    .find(previous),
            };
            if let Some(row) = row {
                if let Some(result) = &mut audition {
                    if row["media"][0].is_null() {
                        return Ok(TerminalArchive::AudioExpired);
                    }
                    attach_result(result, &row);
                }
                return Ok(TerminalArchive::Recorded);
            }
            if audition.is_some() {
                // Only a live render handoff may supply bytes or a scratch
                // path to the archive. A stored receipt may refer to a
                // retained row but cannot reconstruct a missing render.
                return Ok(TerminalArchive::AudioExpired);
            }
        }
        // Resolve a panel round interrupted before the terminal took its
        // claim. Only dispatched calls can have an unknown outcome.
        let mut rows = super::close_unanswered_round(&dir, &mut view, &[]);
        let closed = !rows.is_empty();
        super::turns::check_pairing(&view).map_err(|error| format!("sessions: {error}"))?;
        let text = format!("External terminal activity at revision {revision}: {tools}.");
        let mut row = json!({"role":"user","message_meta":message_meta(MessageKind::HostNotice),"content":text});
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
            attach_result(result, &row);
        }
        row["terminal_operation"] = json!(operation);
        let saved = saved_message(&row).ok_or("Invalid activity")?;
        view.push(saved.clone());
        rows.push(saved);
        super::turns::check_pairing(&view).map_err(|error| format!("sessions: {error}"))?;
        let stamp = now();
        let written = self.append(&dir, &[turn_record(&stamp, rows)])?;
        if closed {
            super::turns::spend_started(&dir, &Default::default());
        }
        meta.tokens = written.kept_tokens(&view);
        meta.updated = stamp;
        write_meta(&dir, &meta)?;
        Ok(TerminalArchive::Recorded)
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

    /// Resolve only a retained descriptor. A receipt cannot turn an arbitrary
    /// path into a file read, even if someone changes the saved JSON.
    pub(crate) fn terminal_artifact(&self, session: &str, result: &Value) -> Result<Value, String> {
        let path = result["clip"]["path"].as_str().ok_or("No clip")?;
        self.terminal_rows(session, |row| {
            super::is_audition(row)
                && row["media"][0] == result["clip"]
                && row["source_render"] == result["source_render"]
        })?;
        let preview = crate::commands::read_saved_audition(&self.root, Path::new(path))?;
        let render = result["source_render"].as_str().and_then(|path| {
            crate::commands::saved_audition_render_path(&self.root, Path::new(path)).ok()
        });
        Ok(
            json!({"ok":true,"audio":preview,"source_render":render,"clip":result["clip"],
            "start_s":result["start_s"],"end_s":result["end_s"],"truncated":result["truncated"]}),
        )
    }
}
