//! Advance the model's observed document only through an owned transaction
//! transition. Collect committed entries in the turn that produced them.
use super::{
    CommitError, CommitFailure, Ending, Host, Ran, Turn, host::batch::BatchClose, wire::Call,
};
use oc_dsl::change::{ChangeSet, MAX_CHANGES};
use serde_json::{Map, Value, json};

impl<H: Host> Turn<'_, H> {
    pub(super) async fn explicit_transaction(
        &mut self,
        call: &Call,
        args: Map<String, Value>,
        mut ran: Ran,
    ) -> Result<Ran, Ending> {
        let name = call.name.as_str();
        let args = Value::Object(args);
        if let Err(error) = crate::tool_registry::panel_tool_in(name, self.spec.toolsets.as_deref())
            .and_then(|definition| crate::tool_registry::validate_args(&definition, &args))
        {
            ran.result = crate::ai::skill_hints::refusal(&error);
            ran.failed = true;
            return Ok(ran);
        }
        let begin = name == "transaction_begin";
        if begin == self.explicit_batch {
            ran.result = json!({ "error": if begin { "A transaction is already open for this turn." } else { "No transaction is open for this turn." } });
            ran.failed = true;
            return Ok(ran);
        }
        self.mark_started(call).await?;
        self.stop_if_cancelled()?;
        if begin {
            let label = args["label"]
                .as_str()
                .unwrap_or(&self.spec.label)
                .to_owned();
            if let Err(error) = self.host.begin_batch(&label).await {
                ran.result = crate::ai::skill_hints::refusal(&error);
                ran.failed = true;
                return Ok(ran);
            }
            self.batch = true;
            self.explicit_batch = true;
            let live = self.host.refresh().await;
            self.bind_batch(&live);
            ran.result = json!({ "active": true, "label": label, "revision": live.revision, "content_epoch": live.epoch });
        } else {
            let close = self.commit_open_batch().await;
            ran.result = json!({ "committed": close.publication.is_some() });
            attach_commit(&mut ran.result, &close);
            ran.failed = self
                .commit_error
                .as_ref()
                .is_some_and(|error| error.failure == CommitFailure::Commit);
        }
        ran.deferred = true;
        Ok(ran)
    }

    pub(super) async fn commit_open_batch(&mut self) -> BatchClose {
        let changes = self.host.batch_changes().await;
        let closed = self.host.commit_batch().await;
        if let Err(error) = &closed.outcome {
            self.commit_error = Some(error.clone());
            if error.failure == CommitFailure::Commit {
                return closed;
            }
        }
        self.batch = false;
        self.explicit_batch = false;
        self.known_base_epoch = None;

        if let Some(publication) = closed.publication {
            // A no-op may close while the model has an older observation.
            // Use the close receipt only for the exact working state we saw.
            if self.expected.transaction_id == Some(publication.batch)
                && self.expected.revision == publication.before.revision
                && self.expected.epoch == Some(publication.before.content_epoch)
            {
                self.expected.revision = publication.after.revision;
                self.expected.epoch = Some(publication.after.content_epoch);
            }
            if self.independent
                && closed.journal_entry.is_none()
                && publication.before.revision == publication.after.revision
                && publication.before.content_epoch == publication.after.content_epoch
            {
                self.edits = self.committed_edits;
            }
        }
        self.expected.transaction_id = None;
        self.committed_edits = self.edits;
        if self.independent
            && let Some(id) = closed.journal_entry
        {
            self.journal_entries.push(id);
        }
        if let Some(changes) = changes.filter(|changes| !changes.is_empty()) {
            join_changes(&mut self.committed_changes, changes);
        }
        self.host.refresh().await;
        closed
    }

    pub(super) async fn abort_open_batch(&mut self) -> Option<Value> {
        let receipt = match self.host.abort_batch().await {
            Ok(receipt) => receipt,
            Err(error) => {
                self.commit_error = Some(CommitError::commit(format!(
                    "The unpublished transaction could not be rolled back: {error}"
                )));
                return None;
            }
        };
        self.batch = false;
        self.explicit_batch = false;
        self.edits = self.committed_edits;
        let live = self.host.refresh().await;
        if self.known_base_epoch.is_some()
            && live.epoch == self.known_base_epoch
            && receipt["revision"].as_u64() == Some(live.revision)
            && live.transaction_id.is_none()
        {
            self.expected = live;
        } else {
            self.expected.transaction_id = None;
        }
        self.known_base_epoch = None;
        Some(receipt)
    }
}

pub(super) fn attach_commit(result: &mut Value, report: &BatchClose) {
    if !result.is_object() {
        return;
    }
    if let Some(publication) = report.publication {
        result["revision"] = json!(publication.after.revision);
        result["content_epoch"] = json!(publication.after.content_epoch);
        result["provisional"] = json!(false);
    }
    if let Some(entry) = report.journal_entry {
        result["journal_entry"] = json!(entry);
    }
    if let Err(error) = &report.outcome {
        result["commit_failure"] = json!(error.failure);
        result["commit_error"] = json!(error.message);
    }
}

fn join_changes(existing: &mut Option<ChangeSet>, next: ChangeSet) {
    let all = existing.get_or_insert_with(|| ChangeSet {
        changes: Vec::new(),
        more: 0,
    });
    let capacity = MAX_CHANGES.saturating_sub(all.changes.len());
    let omitted = next.changes.len().saturating_sub(capacity);
    all.more = all
        .more
        .saturating_add(next.more)
        .saturating_add(omitted as u32);
    all.changes.extend(next.changes.into_iter().take(capacity));
}
