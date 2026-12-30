//! The ledger indexes recent IDs. An active reservation publishes its state with the receipt.
//! The individual receipt remains authoritative for progress and retries.
use super::{
    Binding, Error, Phase, Receipt, Result, Store, ToolId, Value, directory, ledger, scope,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Reserved,
    Started,
    Committed,
    Succeeded,
    Cancelled,
    Failed,
    Inspect,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Summary {
    pub(super) id: String,
    scope: String,
    tools: Vec<String>,
    pub(super) edit: bool,
    pub(super) state: State,
}

impl Summary {
    pub(super) fn from_receipt(receipt: &Receipt, reply: Option<&Value>) -> Option<Self> {
        let record = &receipt.record;
        if record.tools.is_empty() {
            return None;
        }
        let state = if record.committed.is_some() {
            State::Committed
        } else if let Some(reply) = reply {
            if reply["ok"] == true {
                State::Succeeded
            } else if reply["outcome"]["applied"]["state"] == "done"
                || reply["code"] == "indeterminate"
            {
                State::Inspect
            } else if reply["code"] == "cancelled" {
                State::Cancelled
            } else {
                State::Failed
            }
        } else {
            match record.phase? {
                Phase::Reserved => State::Reserved,
                Phase::Started => State::Started,
            }
        };
        Some(Self {
            id: receipt.entry.id.clone(),
            scope: record.scope.clone(),
            tools: record.tools.clone(),
            edit: record
                .tools
                .iter()
                .any(|name| ToolId::parse(name).is_some_and(|tool| tool.effects().document_write)),
            state,
        })
    }
}

pub(in crate::agent_api::session) fn list(
    store: &Store,
    binding: &Binding,
    authorize: impl Fn(ToolId) -> Result<()>,
) -> Result<Value> {
    let dir = directory(store, binding)?;
    let scope = scope(binding);
    let mut items = Vec::new();
    for item in ledger::recent(&dir)? {
        if !crate::ai::agent_loop::host::valid_request_id(&item.id)
            || !(1..=16).contains(&item.tools.len())
        {
            return Err(Error::SessionStore);
        }
        if item.scope == scope && super::authorize_tools(&item.tools, &authorize).is_ok() {
            items.push(json!({"id":item.id,"tools":item.tools,"state":item.state}));
        }
    }
    Ok(json!({"ok":true,"items":items}))
}
