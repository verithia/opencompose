//! Turn-owned project transactions and their publication and persistence.

use super::super::CommitError;
use crate::ai::sessions::Store;
use crate::state::{
    AppState, ClosedTransaction, TransactionAction, TransactionBaseMode, TransactionPublication,
};

/// A turn reports success only after its committed edits reach the working file.
/// Commits a batch a gone turn left open, so the edits that landed stay, and
/// then writes the project file. `None` means no loop-owned batch is open; a
/// `/call` client's open batch is its live transaction and is left alone. The
/// inner `Err` is why the file was not written; the commit stands either way.
pub(crate) fn commit_stranded(state: &AppState) -> Result<Option<Result<(), String>>, String> {
    let Some(owner) = state
        .batch_owner()
        .filter(|open| stranded_loop_batch(Some(open)))
    else {
        return Ok(None);
    };
    let receipt = crate::agent_api::transaction_commit(state, &owner)?;
    Ok(Some(
        crate::project_persist::flush_receipt(state, &receipt).map(|_| ()),
    ))
}

/// Opens a turn's batch, committing a stranded one first. A stranded batch
/// whose file write fails still closed, so the new batch opens: the turn's own
/// commit writes the whole project again and reports a file it cannot write.
/// Returns what happened to a stranded batch, if there was one.
#[cfg(test)]
pub(crate) fn begin_loop_batch(
    state: &AppState,
    label: String,
    owner: String,
    session: &str,
) -> Result<Option<Result<(), String>>, String> {
    begin_turn_batch(state, label, owner, session, None)
}

pub(super) fn begin_turn_batch(
    state: &AppState,
    label: String,
    owner: String,
    session: &str,
    turn: Option<String>,
) -> Result<Option<Result<(), String>>, String> {
    let stranded = commit_stranded(state)?;
    // The binding and the batch open under the same state lock, so a file
    // opened meanwhile cannot receive the batch the conversation did not bind.
    let mut inner = state.lock_inner();
    let open = inner.file_path.clone();
    let (_, meta) = Store::config()
        .find(session)
        .map_err(|error| format!("The conversation's binding could not be read: {error}"))?;
    let status = crate::ai::sessions::binding_status(&meta, open.as_deref());
    if let Some(mismatch) = status.mismatch() {
        return Err(format!(
            "{} This turn cannot edit the open file; stop it and bind the conversation to that \
             file before trying again.",
            mismatch.message()
        ));
    }
    inner.begin_transaction(label, owner)?;
    if inner.authored.is_some()
        && let Some(batch) = &mut inner.transaction
    {
        batch.turn = turn;
    }
    Ok(stranded)
}

pub struct BatchClose {
    pub(crate) publication: Option<TransactionPublication>,
    pub(crate) journal_entry: Option<u64>,
    pub(crate) outcome: Result<(), CommitError>,
}

impl BatchClose {
    pub(super) fn refused(error: CommitError) -> Self {
        Self {
            publication: None,
            journal_entry: None,
            outcome: Err(error),
        }
    }

    pub(super) fn committed(commit: ClosedTransaction, outcome: Result<(), CommitError>) -> Self {
        Self {
            publication: Some(commit.publication),
            journal_entry: commit.journal_entry,
            outcome,
        }
    }
}

pub(super) fn commit(
    state: &AppState,
    owner: &str,
) -> Result<(serde_json::Value, ClosedTransaction), CommitError> {
    crate::agent_api::transaction_close(
        state,
        owner,
        TransactionAction::Commit,
        TransactionBaseMode::Close,
    )
    .map_err(CommitError::commit)
}

pub(super) fn save(state: &AppState, receipt: &serde_json::Value) -> Result<(), CommitError> {
    crate::project_persist::flush_receipt(state, receipt)
        .map(|_| ())
        .map_err(|reason| {
            CommitError::save(format!(
                "The edits are committed in memory but the project file was not written: {reason}"
            ))
        })
}

#[cfg(test)]
pub(crate) fn commit_batch_and_save(state: &AppState, owner: &str) -> BatchClose {
    match commit(state, owner) {
        Ok((receipt, closed)) => BatchClose::committed(closed, save(state, &receipt)),
        Err(error) => BatchClose::refused(error),
    }
}

/// Whether the open batch was left by a backend turn that is gone. It is
/// asked by a turn that holds the request slot, and a turn holds the slot for
/// as long as its batch is open, so every loop-owned batch it sees is
/// stranded, whatever conversation it belongs to. A `/call` client's batch is
/// still in use.
fn stranded_loop_batch(open: Option<&str>) -> bool {
    open.is_some_and(crate::state::loop_batch_owner)
}
