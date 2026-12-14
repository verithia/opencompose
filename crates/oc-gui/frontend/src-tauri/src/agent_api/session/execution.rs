//! The service slot stays owned through rollback, history sync, publication,
//! activity recording and the durable final receipt, even after a disconnect.
use super::{
    Action, AppState, AppStateInner, Binding, Client, Error, Host, Result, SessionMeta, Value,
    json, policy, receipt,
};
use crate::{state, tool_registry::ToolId};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Version {
    revision: u64,
    epoch: u64,
}

impl Version {
    pub(super) fn of(inner: &AppStateInner) -> Self {
        Self {
            revision: inner.revision,
            epoch: inner.content_epoch,
        }
    }
}

pub(super) struct Job {
    binding: Binding,
    id: String,
    completed: usize,
    total: usize,
    finalizing: bool,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub(super) fn new(binding: &Binding, id: &str, total: usize) -> Self {
        Self {
            binding: binding.clone(),
            id: id.to_owned(),
            completed: 0,
            total,
            finalizing: false,
            cancel: Arc::default(),
        }
    }

    pub(super) fn poll(&mut self, action: &Action) -> Result<Value> {
        let (Action::Progress { binding, id } | Action::Cancel { binding, id }) = action else {
            return Err(Error::Busy);
        };
        if binding != &self.binding || id != &self.id {
            return Err(Error::NotFound);
        }
        if matches!(action, Action::Cancel { .. }) {
            if self.finalizing {
                return Err(Error::TooLate);
            }
            self.cancel.store(true, Ordering::Release);
        }
        Ok(
            json!({"ok":true,"state":if self.finalizing{"finalizing"}else{"running"},
            "completed":self.completed,"total":self.total,"cancel_requested":self.cancel.load(Ordering::Acquire)}),
        )
    }
}

/// Release the scratch pin even if final revalidation or archiving fails.
#[derive(Default)]
struct Handoff(Option<std::path::PathBuf>);

impl Drop for Handoff {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            crate::commands::audition_scratch::finish_handoff(path);
        }
    }
}

struct Running<'a>(&'a Host);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running = None;
    }
}

pub(super) fn idle(inner: &AppStateInner) -> Result<()> {
    if inner.transaction.is_some()
        || inner.previewing()
        || inner.undo.is_in_gesture()
        || inner.discard_pending
        || inner.exit_ready
        || inner.audio.recorder.recording()
        || inner.audio.midi_recorder.recording()
    {
        return Err(Error::Busy);
    }
    Ok(())
}

struct Batch<'a> {
    state: &'a AppState,
    owner: &'a str,
    history: Option<state::UndoHistory>,
    base: Version,
}

impl<'a> Batch<'a> {
    fn begin(state: &'a AppState, owner: &'a str) -> Result<Self> {
        let history = state.lock_inner().undo.take_copy();
        let snapshot = state
            .begin_owned_transaction("Terminal edit".into(), owner.to_owned())
            .map_err(|_| Error::Busy)?;
        Ok(Self {
            state,
            owner,
            history: Some(history),
            base: Version {
                revision: snapshot.revision,
                epoch: snapshot.content_epoch,
            },
        })
    }

    fn commit(mut self) -> Result<()> {
        self.state
            .commit_owned_transaction(Some(self.owner))
            .map_err(|_| Error::ToolFailed)?;
        self.history = None;
        Ok(())
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if let Some(history) = self.history.take()
            && self
                .state
                .rollback_owned_transaction(Some(self.owner))
                .is_ok()
        {
            // These provisional changes are never observable by another
            // editor. Preserve even a redo branch discarded by an early edit.
            let mut inner = self.state.lock_inner();
            inner.undo.put_back(history);
            inner.revision = self.base.revision;
            // An inverse can clear the transaction's changed flag while
            // advancing its epoch. Aborted terminal edits expose neither.
            inner.content_epoch = self.base.epoch;
            if let Some(doc) = &mut inner.authored {
                doc.project.revision = self.base.revision;
            }
        }
    }
}

impl Client<'_> {
    fn checkpoint(&self, completed: usize, finalizing: bool) -> Result<Arc<AtomicBool>> {
        let mut control = self.host.control.lock().map_err(|_| Error::Busy)?;
        let job = control.running.as_mut().ok_or(Error::Busy)?;
        if job.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        job.completed = completed;
        job.finalizing = finalizing;
        Ok(job.cancel.clone())
    }

    pub(super) fn execute_and_record(
        &self,
        binding: &Binding,
        version: Version,
        clips: bool,
        meta: SessionMeta,
        calls: Vec<policy::Call>,
        receipt: receipt::Receipt,
    ) -> Result<Value> {
        let _running = Running(self.host);
        let checked = policy::check(calls, &meta, clips, self.host.edits, version.revision);
        let reply = checked.and_then(|calls| self.execute(binding, version, &meta, calls));
        let mut reply = reply.unwrap_or_else(Error::reply);
        reply["host"] = json!(binding.host);
        if !reply["revision"].is_u64() {
            reply["revision"] = json!(self.state.lock_inner().revision);
        }
        receipt.finish(reply)
    }

    fn checked_document(
        &self,
        binding: &Binding,
        version: Version,
        meta: &SessionMeta,
        own_batch: bool,
    ) -> Result<std::sync::MutexGuard<'_, AppStateInner>> {
        let inner = self.state.lock_inner();
        let current = self.check(binding, &inner)?;
        if current.created != meta.created
            || current.permission != meta.permission
            || current.tool_surface != meta.tool_surface
        {
            return Err(Error::Binding);
        }
        if !own_batch {
            idle(&inner)?;
            if Version::of(&inner) != version {
                return Err(Error::Stale);
            }
        } else if inner.revision != version.revision {
            return Err(Error::Stale);
        }
        Ok(inner)
    }

    fn dispatch_scoped(
        &self,
        id: ToolId,
        args: &Value,
        binding: &Binding,
        owner: &str,
    ) -> Result<Value> {
        use crate::{content_library, soundfont_store};
        match id {
            ToolId::ContentLibraries => {
                let listing = content_library::list(&content_library::default_catalogue_path())
                    .map_err(|_| Error::ToolFailed)?;
                let mut listing = json!(listing);
                listing["soundfonts"] = json!(
                    soundfont_store::installed(&soundfont_store::dir())
                        .map_err(|_| Error::ToolFailed)?
                );
                listing["discovered_soundfonts"] = json!([]);
                Ok(listing)
            }
            ToolId::SoundfontsList => Ok(json!(
                soundfont_store::registered_listing(&soundfont_store::dir(), &[])
                    .map_err(|_| Error::ToolFailed)?
            )),
            ToolId::AnalyzeNotes | ToolId::AudioAnalyze | ToolId::AudioCompare => {
                let keys: &[&str] = if id == ToolId::AudioCompare {
                    &["reference", "candidate"]
                } else {
                    &["path"]
                };
                let mut scoped = args.clone();
                for &key in keys {
                    let path = args[key].as_str().ok_or(Error::InvalidArgs)?;
                    let retained = self
                        .host
                        .store
                        .terminal_render(&binding.session, path)
                        .map_err(|_| Error::Archive)?;
                    scoped[key] = json!(retained);
                }
                crate::agent_tools::audio_analysis::dispatch(id, &scoped)
                    .map_err(|_| Error::ToolFailed)
            }
            _ => (self.dispatch)(id, args, owner),
        }
    }

    fn execute(
        &self,
        binding: &Binding,
        version: Version,
        meta: &SessionMeta,
        mut calls: Vec<policy::Checked>,
    ) -> Result<Value> {
        let revision = version.revision;
        // Only the base IDs are visible to the caller. Reject guesses at
        // provisional epochs even when a source edit precedes the operation.
        if calls.len() > 1
            && calls.iter().any(|call| {
                call.id == ToolId::ClipOperation
                    && call
                        .args
                        .get("expected_content_epoch")
                        .is_some_and(|epoch| epoch.as_u64() != Some(version.epoch))
            })
        {
            return Err(Error::Stale);
        }
        // Only placement operations preserve target IDs across staged edits.
        let placement_only = calls.iter().all(|c| c.id == ToolId::ClipOperation);
        let placements = calls.len() > 1 && placement_only;
        let first = calls[0].id;
        let edit = first.metadata().mutation;
        let history = matches!(first, ToolId::Undo | ToolId::Redo);
        let audition = first == ToolId::AuditionRange;
        let owner = state::terminal_owner(&binding.session);
        if edit && !(self.ready)(revision) {
            return Err(Error::PendingDraft);
        }
        let writing = edit.then(|| self.state.terminal_edit());
        // Only an attached, typed placement edit keeps the session IDs.
        // A source rewrite in the same batch can reuse them for other targets.
        let placement_base = {
            let inner = self.checked_document(binding, version, meta, false)?;
            (placement_only && !self.host.standalone() && inner.authored.is_some()).then(|| {
                json!({
                    "document_start": inner.document_start,
                    "revision": version.revision,
                    "content_epoch": version.epoch,
                    "save_epoch": inner.save_epoch,
                })
            })
        };
        if edit && self.host.standalone() {
            drop(self.checked_destination(binding)?);
        }
        let _acting = crate::edit_history::act_as(crate::edit_history::Author::from_caller(&owner));
        let batch = if edit && !history {
            Some(Batch::begin(self.state, &owner)?)
        } else {
            None
        };
        let mut handoff = Handoff::default();
        let mut results = Vec::new();
        let mut size = 0usize;
        let mut staged_epoch = version.epoch;
        for (index, call) in calls.iter_mut().enumerate() {
            let cancel = self.checkpoint(index, history)?;
            if placements {
                // The client sees only the batch base. A no-op can leave the
                // provisional epoch unchanged, so carry it from the last result.
                call.args["expected_content_epoch"] = json!(staged_epoch);
            }
            super::super::guard_mutation(self.state, call.id.name(), &call.args, &owner)
                .map_err(|_| Error::Busy)?;
            let result = if audition {
                super::super::dispatch_audition(
                    self.state,
                    &call.args,
                    &owner,
                    Some(cancel.clone()),
                )
                .map_err(|_| Error::ToolFailed)
            } else {
                self.dispatch_scoped(call.id, &call.args, binding, &owner)
            };
            if audition && let Ok(delivery) = &result {
                handoff.0 = delivery["source_render"].as_str().map(Into::into);
            }
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            let mut result = result?;
            if call.id == ToolId::ReadSkill && self.state.lock_inner().authored.is_some() {
                crate::agent_tools::reference::scope_clip_skill(&mut result, None);
            }
            if result["ok"] == false || result["valid"] == false {
                // A failure is a typed refusal. Never echo user DSL or
                // untrusted text from an exception as a transport diagnostic.
                return Ok(json!({"ok":false,"code":Error::ToolFailed,"index":index,
                    "tool_code":result["code"],"skill":result["skill"]}));
            }
            if placements {
                staged_epoch = result["content_epoch"].as_u64().ok_or(Error::ToolFailed)?;
            }
            if edit {
                // Mutation snapshots belong to the GUI event. The caller
                // receives the final revision, never a provisional snapshot.
                result = json!({"tool":call.id.name(),"warnings":result["warnings"]});
            }
            size = size.saturating_add(result.to_string().len());
            if size > receipt::MAX_RESULT - 4096 {
                return Err(Error::TooLarge);
            }
            results.push(result);
        }
        self.checkpoint(calls.len(), true)?;
        // Writers still hold the document guard through publication. Reads
        // keep the final validation lock until their revision and content
        // epoch are captured, so a later edit cannot stamp an older result.
        let mut inner = if let Some(batch) = batch {
            drop(self.checked_document(binding, version, meta, true)?);
            batch.commit()?;
            self.state.lock_inner()
        } else if history {
            self.state.lock_inner()
        } else {
            self.checked_document(binding, version, meta, false)?
        };
        let mut result = if results.len() == 1 {
            results.pop().unwrap()
        } else {
            Value::Array(results)
        };
        // Report only the final authored state. An intermediate edit can make
        // an owner unavailable until the next call in the same batch.
        let playback_gap_code = edit
            .then(|| {
                inner
                    .authored
                    .as_ref()?
                    .playback_gap
                    .as_ref()
                    .map(|gap| gap.code.clone())
            })
            .flatten();
        let changed = edit && inner.revision != revision;
        let current = inner.revision;
        let epoch = inner.content_epoch;
        let mut warning = None;
        if changed {
            inner.sync_history();
            if self.flush_standalone(binding, &mut inner).is_err() {
                warning = Some(Error::SaveFailed);
            }
        }
        // A clip batch can return to its original text and IDs with a new
        // epoch. The desktop still needs the committed base for its next edit.
        // No save, undo entry or activity record belongs to this refresh.
        let refresh_base =
            edit && !self.host.standalone() && inner.authored.is_some() && epoch != version.epoch;
        let mut notification = (changed || refresh_base)
            .then(|| {
                super::super::external_project_notification(&inner, first.name(), &owner, &result)
            })
            .flatten();
        if changed && let (Some(event), Some(base)) = (&mut notification, placement_base) {
            event["terminal_placement_base"] = base;
        }
        drop(inner);
        drop(writing);
        let synchronized = notification.is_none_or(self.notify);
        if changed || audition {
            let tools = calls
                .iter()
                .map(|call| call.id.name())
                .collect::<Vec<_>>()
                .join(", ");
            if self
                .host
                .store
                .record_terminal(
                    &binding.session,
                    &tools,
                    current,
                    audition.then_some(&mut result),
                )
                .is_err()
            {
                warning.get_or_insert(Error::SessionStore);
                result = Value::Null;
            }
        }
        let mut receipt = json!({"ok":warning.is_none(),"code":warning,"revision":current,"content_epoch":epoch,
            "changed":changed,"ui_synced":synchronized,"result":result});
        if let Some(code) = playback_gap_code {
            receipt["playback_gap_code"] = Value::String(code);
        }
        Ok(receipt)
    }
}
